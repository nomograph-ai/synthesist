//! Long-lived reader: one process holds the index open for reading
//! while other processes run ordinary commands.
//!
//! The holder is this test binary re-executed in child mode
//! (`SUBSTRATE_HOLD_DIR` set): it opens the index with the substrate's
//! own `Gamma::open`, as any synthesist read does, records how many
//! claims it sees, signals ready, and keeps the handle until told to
//! stop (at most 60 s). Then it counts again through the same handle
//! and records that too. While it holds the index the parent runs
//! reads and writes through the CLI.
//!
//! Expected: every command succeeds while a reader is open; writes
//! are indexed (an update in place or on a copy, or a rebuild by
//! rename; none needs the holder's lock) and are visible to the next
//! command; the holder keeps reading its own consistent snapshot (the
//! read transaction its `Gamma` pinned, or the old file) the whole
//! time.
//!
//! Run: `cargo test --release --test substrate_long_reader -- --nocapture`

mod substrate;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use serde_json::json;
use substrate::harness::{self, CmdResult, Estate};

const HOLD_ENV: &str = "SUBSTRATE_HOLD_DIR";

/// Child-mode entry point. A no-op unless `SUBSTRATE_HOLD_DIR` is set.
#[test]
fn child_hold_index_open() {
    let Ok(dir) = std::env::var(HOLD_ENV) else {
        return;
    };
    let dir = Path::new(&dir);
    let claims = dir.join("claims");
    let g = nomograph_claim::gamma::Gamma::open(&claims.join("_index.gamma"), &claims)
        .expect("holder: open gamma index");
    let before = g.count_total().expect("holder: count before");
    std::fs::write(dir.join("hold.ready"), before.to_string()).unwrap();
    let t = Instant::now();
    while !dir.join("hold.stop").exists() && t.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let after = g.count_total().expect("holder: count after");
    std::fs::write(dir.join("hold.done"), after.to_string()).unwrap();
    drop(g);
}

/// Start the holder and wait until it has the index open; returns the
/// child and the claim count it saw.
fn spawn_holder(dir: &Path) -> (Child, usize) {
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "child_hold_index_open",
            "--exact",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env(HOLD_ENV, dir)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let t = Instant::now();
    while !dir.join("hold.ready").exists() {
        assert!(
            t.elapsed() < Duration::from_secs(120),
            "holder never became ready"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The file is created then written; retry until it parses.
    let count = loop {
        if let Ok(n) = std::fs::read_to_string(dir.join("hold.ready"))
            .unwrap_or_default()
            .trim()
            .parse()
        {
            break n;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    (child, count)
}

/// Stop the holder; returns the claim count it saw at the end.
fn stop_holder(dir: &Path, mut child: Child) -> usize {
    std::fs::write(dir.join("hold.stop"), b"").unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "holder failed");
    std::fs::read_to_string(dir.join("hold.done"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn total_claims(r: &CmdResult) -> u64 {
    r.json()["total_claims"]
        .as_u64()
        .expect("status total_claims")
}

#[test]
fn commands_succeed_while_a_reader_holds_the_index() {
    let e = Estate::from_env();
    let slot = e.manifest.storm[0].clone();
    let ts = format!("{}/{}", slot.tree, slot.spec);
    assert!(e.run(None, &["status"]).ok, "warm-up status failed");

    let (holder, _) = spawn_holder(e.path());
    let s = Some(slot.session.as_str());
    let rs = vec![
        e.run(None, &["status"]),
        e.run(None, &["task", "list", &ts]),
        e.run(None, &["spec", "show", &ts]),
        e.run(
            s,
            &[
                "discovery",
                "add",
                &ts,
                "--finding",
                "written while a reader holds the index",
            ],
        ),
        e.run(None, &["status"]),
    ];
    stop_holder(e.path(), holder);

    let mut v = harness::summarize(&rs);
    v["estate"] = json!(e.params.name);
    v["profile"] = json!(harness::profile());
    harness::emit("long_reader", v.clone());
    assert_eq!(
        v["failed"],
        json!(0),
        "{} of {} commands failed while a reader held the index: {}",
        v["failed"],
        v["commands"],
        v["errors"]
    );
}

/// A long-lived reader, a writer and several readers at once. The
/// writer's writes are indexed past the holder's open handle; every
/// reader and writer succeeds; each write is visible to the writer's
/// next read; the holder's snapshot stays readable and unchanged.
#[test]
fn long_reader_with_concurrent_writer_and_readers() {
    let e = Estate::from_env();
    let slot = e.manifest.storm[0].clone();
    let ts = format!("{}/{}", slot.tree, slot.spec);
    let warm = e.run(None, &["status"]);
    assert!(warm.ok, "warm-up status failed");
    let claims_before = total_claims(&warm);

    let (holder, held_count) = spawn_holder(e.path());
    let writes = 3usize;
    let readers = 3usize;
    let barrier = Arc::new(Barrier::new(readers + 1));

    let writer = {
        let dir = e.path().to_path_buf();
        let session = slot.session.clone();
        let ts = ts.clone();
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            let mut out = Vec::new();
            let mut missed = 0;
            for i in 0..writes {
                let finding = format!("long-reader write {i}");
                out.push(harness::run(
                    &dir,
                    Some(&session),
                    &["discovery", "add", &ts, "--finding", &finding],
                ));
                let list = harness::run(&dir, None, &["discovery", "list", &ts]);
                let seen = list.json()["discoveries"]
                    .as_array()
                    .is_some_and(|ds| ds.iter().any(|d| d["finding"] == json!(finding)));
                if !seen {
                    missed += 1;
                }
                out.push(list);
            }
            (out, missed)
        })
    };
    let reader_threads: Vec<_> = (0..readers)
        .map(|_| {
            let dir = e.path().to_path_buf();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                (0..4)
                    .map(|_| harness::run(&dir, None, &["status"]))
                    .collect::<Vec<_>>()
            })
        })
        .collect();

    let (mut rs, missed) = writer.join().unwrap();
    for h in reader_threads {
        rs.extend(h.join().unwrap());
    }
    let after = e.run(None, &["status"]);
    let held_after = stop_holder(e.path(), holder);
    rs.push(after.clone());

    let mut v = harness::summarize(&rs);
    v["estate"] = json!(e.params.name);
    v["profile"] = json!(harness::profile());
    v["holder_claims"] = json!(held_count);
    v["holder_claims_after"] = json!(held_after);
    v["claims_after"] = json!(total_claims(&after));
    harness::emit("long_reader_mixed", v.clone());

    assert_eq!(v["failed"], json!(0), "commands failed: {}", v["errors"]);
    assert_eq!(missed, 0, "the writer's next read missed its own write");
    assert!(
        v["rebuilds"].as_u64().unwrap() + v["updates"].as_u64().unwrap() >= 1,
        "writes were never indexed"
    );
    assert_eq!(
        total_claims(&after),
        claims_before + writes as u64,
        "final status does not show every write"
    );
    assert_eq!(
        held_count, held_after,
        "the long-lived reader's snapshot changed under it"
    );
    assert_eq!(held_count as u64, claims_before);
}
