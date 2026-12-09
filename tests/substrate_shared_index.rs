//! The shared gamma index under concurrent `synthesist` processes.
//!
//! - `stale_index_is_updated_once_by_concurrent_readers`: N processes
//!   hit a stale index at once; exactly one brings it current (an
//!   update: the change is one append, so nothing rebuilds), the rest
//!   wait for it and reuse it, and every one of them sees the write
//!   that made the index stale.
//! - `concurrent_reads_overlap`: warm reads in N processes at once take
//!   about as long as one process's reads, not N times as long
//!   (measured; prints a `SUBSTRATE_RESULT` line).
//! - `rebuild_lock_wait_times_out_with_a_clear_error`: with the rebuild
//!   lock held and never released, a command that needs a rebuild fails
//!   after the configured wait (`NOMOGRAPH_INDEX_WAIT_MS`) with an error
//!   naming the lock and its holder, and succeeds once it is released.
//!
//! Knobs: `SUBSTRATE_ESTATE` (small | large), `SUBSTRATE_N` (default 7).

mod substrate;

use std::sync::{Arc, Barrier};
use std::time::Instant;

use serde_json::json;
use substrate::harness::{self, CmdResult, Estate};

/// Run `args` in `n` processes started together; results in worker order.
fn burst(e: &Estate, n: usize, args: &[&str]) -> Vec<CmdResult> {
    let barrier = Arc::new(Barrier::new(n));
    let handles: Vec<_> = (0..n)
        .map(|_| {
            let dir = e.path().to_path_buf();
            let barrier = barrier.clone();
            let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            std::thread::spawn(move || {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                barrier.wait();
                harness::run(&dir, None, &args)
            })
        })
        .collect();
    handles.into_iter().map(|h| h.join().unwrap()).collect()
}

#[test]
fn stale_index_is_updated_once_by_concurrent_readers() {
    let n = harness::env_usize("SUBSTRATE_N", 7);
    let e = Estate::from_env();
    let slot = e.manifest.storm[0].clone();
    let ts = format!("{}/{}", slot.tree, slot.spec);
    assert!(e.run(None, &["status"]).ok, "warm-up status failed");

    // One write: the index is now stale (the writer does not read after
    // appending, so nobody has rebuilt yet).
    let finding = "written just before the herd";
    let w = e.run(
        Some(&slot.session),
        &["discovery", "add", &ts, "--finding", finding],
    );
    assert!(w.ok, "write failed: {}", w.stderr);
    assert_eq!(w.rebuilds + w.updates, 0, "the write itself indexed");

    let t = Instant::now();
    let rs = burst(&e, n, &["discovery", "list", &ts]);
    let wall = harness::ms(t);
    let rebuilds: usize = rs.iter().map(|r| r.rebuilds).sum();
    let updates: usize = rs.iter().map(|r| r.updates).sum();
    let reuses: usize = rs.iter().map(|r| r.reuses).sum();
    let mut v = harness::summarize(&rs);
    v["estate"] = json!(e.params.name);
    v["profile"] = json!(harness::profile());
    v["n"] = json!(n);
    v["wall_ms"] = json!(harness::r1(wall));
    harness::emit("herd", v.clone());

    for r in &rs {
        assert!(r.ok, "reader failed: {}", r.err_line());
        let found = r.json()["discoveries"]
            .as_array()
            .is_some_and(|ds| ds.iter().any(|d| d["finding"] == json!(finding)));
        assert!(found, "a reader was served an index without the write");
    }
    assert_eq!(
        (updates, rebuilds),
        (1, 0),
        "{n} concurrent readers of a stale index ran {updates} updates and {rebuilds} \
         rebuilds ({reuses} reused one)"
    );
}

#[test]
fn concurrent_reads_overlap() {
    let n = harness::env_usize("SUBSTRATE_N", 7);
    let reps = harness::env_usize("SUBSTRATE_REPS", 3);
    let e = Estate::from_env();
    assert!(e.run(None, &["status"]).ok, "warm-up status failed");

    // One process at a time.
    let t = Instant::now();
    let mut solo = Vec::new();
    for _ in 0..reps {
        solo.push(e.run(None, &["status"]));
    }
    let solo_ms = harness::ms(t);
    // n processes at once, each doing the same reps.
    let t = Instant::now();
    let mut all = Vec::new();
    for _ in 0..reps {
        all.extend(burst(&e, n, &["status"]));
    }
    let par_ms = harness::ms(t);

    assert!(solo.iter().chain(&all).all(|r| r.ok), "a read failed");
    assert_eq!(
        all.iter().map(|r| r.rebuilds + r.updates).sum::<usize>(),
        0,
        "warm reads re-indexed"
    );
    let serial_ms = solo_ms * n as f64;
    let v = json!({
        "estate": e.params.name,
        "profile": harness::profile(),
        "n": n,
        "reps": reps,
        "solo_ms": harness::r1(solo_ms),
        "parallel_ms": harness::r1(par_ms),
        "serialised_estimate_ms": harness::r1(serial_ms),
        "speedup_vs_serial": harness::r1(serial_ms / par_ms),
        "p50_ms": harness::r1(harness::pct(&all.iter().map(|r| r.ms).collect::<Vec<_>>(), 50.0)),
    });
    harness::emit("parallel_reads", v);
}

#[cfg(unix)]
#[test]
fn rebuild_lock_wait_times_out_with_a_clear_error() {
    use std::io::Write;
    use std::os::unix::io::AsRawFd;

    let e = Estate::from_env();
    // No index yet: the first read must rebuild, so it needs the lock.
    let lock_path = e.claims().join("_view2.gamma.lock");
    let mut lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&lock_path)
        .unwrap();
    // SAFETY: valid descriptor, integer flags only.
    let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "could not take the rebuild lock");
    lock.write_all(b"pid 4242 since 0\n").unwrap();

    let t = Instant::now();
    let r = harness::run_env(
        e.path(),
        None,
        &["status"],
        &[("NOMOGRAPH_INDEX_WAIT_MS", "300")],
    );
    let ms = harness::ms(t);
    assert!(!r.ok, "status succeeded without the rebuild lock");
    let err = r.err_line();
    assert!(
        err.contains("timed out") && err.contains("rebuild lock") && err.contains("pid 4242"),
        "unclear timeout error: {}",
        r.stderr
    );
    assert!(ms < 10_000.0, "timeout of 300 ms took {ms} ms");

    drop(lock);
    let r = e.run(None, &["status"]);
    assert!(
        r.ok,
        "status failed after the lock was released: {}",
        r.stderr
    );
}
