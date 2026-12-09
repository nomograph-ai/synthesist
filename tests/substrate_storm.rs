//! Command storm: N concurrent agents run a mixed sequence of real
//! `synthesist` commands against ONE estate, each in its own session.
//!
//! Each worker is a thread that runs its commands one after another,
//! every command a fresh `synthesist` OS process -- exactly what an
//! agent harness does. Per round a worker runs, in its own slot
//! (`storm/w<k>`, session `storm-w<k>`, already in EXECUTE):
//!
//!   status; task list; spec show; task claim; task done; discovery add
//!
//! Records per-command success, how many failures are redb's
//! "Database already open", and latency p50/p95/max, overall and by
//! command kind. Prints one `SUBSTRATE_RESULT` line.
//!
//! Workers start together and, by default, run back to back (a stress
//! burst). `SUBSTRATE_THINK_MS` adds a per-command pause (+/-50%
//! seeded jitter) to model agents that think between commands; with
//! no think time a worker that loses the lock fails its whole sequence
//! within milliseconds, so failure counts are bursty.
//!
//! Desired end state: zero failures at any N. Today concurrent
//! commands fail with "Database already open" because every command
//! opens the index with an exclusive lock and fails instead of waiting.
//!
//! Run: `SUBSTRATE_N=7 SUBSTRATE_ESTATE=small cargo test --release
//!       --test substrate_storm -- --ignored --nocapture`

mod substrate;

use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use serde_json::json;
use substrate::estate::Rng;
use substrate::harness::{self, CmdResult, Estate};

/// Run the storm with `n` workers x `rounds` rounds; returns all
/// results and the wall time.
fn storm(e: &Estate, n: usize, rounds: usize, think_ms: u64) -> (Vec<CmdResult>, f64) {
    assert!(
        n <= e.manifest.storm.len(),
        "estate has {} storm slots; N={n}",
        e.manifest.storm.len()
    );
    assert!(rounds <= e.params.storm_tasks, "rounds > storm tasks");
    let dir = e.path().to_path_buf();
    let barrier = Arc::new(Barrier::new(n));
    let t = Instant::now();
    let handles: Vec<_> = e.manifest.storm[..n]
        .iter()
        .cloned()
        .enumerate()
        .map(|(k, slot)| {
            let dir = dir.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let ts = format!("{}/{}", slot.tree, slot.spec);
                let s = Some(slot.session.as_str());
                let mut out = Vec::new();
                let mut rng = Rng::new(k as u64 + 1);
                let mut step = |r: CmdResult| {
                    out.push(r);
                    if think_ms > 0 {
                        // Think time with +/-50% jitter, seeded per worker.
                        let ms = think_ms / 2 + rng.range(0, think_ms as usize) as u64;
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                };
                barrier.wait();
                for (r, task) in slot.tasks.iter().take(rounds).enumerate() {
                    let finding = format!("storm worker {k} round {r}: observed contention");
                    step(harness::run(&dir, None, &["status"]));
                    step(harness::run(&dir, None, &["task", "list", &ts]));
                    step(harness::run(&dir, None, &["spec", "show", &ts]));
                    step(harness::run(&dir, s, &["task", "claim", &ts, task]));
                    step(harness::run(&dir, s, &["task", "done", &ts, task]));
                    step(harness::run(
                        &dir,
                        s,
                        &["discovery", "add", &ts, "--finding", &finding],
                    ));
                }
                out
            })
        })
        .collect();
    let mut all = Vec::new();
    for h in handles {
        all.extend(h.join().unwrap());
    }
    (all, harness::ms(t))
}

fn run_and_report(n: usize) -> serde_json::Value {
    let rounds = harness::env_usize("SUBSTRATE_ROUNDS", 3);
    let e = Estate::from_env();
    // Agents normally start against a built index: warm it first.
    let warm = e.run(None, &["status"]);
    assert!(warm.ok, "warm-up status failed: {}", warm.stderr);
    let think_ms = harness::env_usize("SUBSTRATE_THINK_MS", 0) as u64;
    let (rs, wall) = storm(&e, n, rounds, think_ms);

    let mut by_kind: BTreeMap<String, Vec<CmdResult>> = BTreeMap::new();
    for r in &rs {
        by_kind.entry(r.kind.clone()).or_default().push(r.clone());
    }
    let mut v = harness::summarize(&rs);
    v["estate"] = json!(e.params.name);
    v["profile"] = json!(harness::profile());
    v["n"] = json!(n);
    v["rounds"] = json!(rounds);
    v["think_ms"] = json!(think_ms);
    v["wall_ms"] = json!(harness::r1(wall));
    v["warm_build_ms"] = json!(harness::r1(warm.ms));
    v["by_kind"] = by_kind
        .iter()
        .map(|(k, rs)| {
            let mut s = harness::summarize(rs);
            s.as_object_mut().unwrap().remove("errors");
            (k.clone(), s)
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    harness::emit("storm", v.clone());
    v
}

/// One agent alone never fails: the harness and the command sequence
/// are valid, so any failure in the concurrent run is contention.
#[test]
fn storm_single_worker_has_no_failures() {
    let v = run_and_report(1);
    assert_eq!(v["failed"], json!(0), "single worker failed: {v}");
}

/// Desired end state: zero failures with N concurrent agents.
/// Fails today with "Database already open".
#[test]
#[ignore = "substrate t6: wait for the index instead of failing; allow many readers"]
fn storm_concurrent_workers_have_no_failures() {
    let n = harness::env_usize("SUBSTRATE_N", 7);
    let v = run_and_report(n);
    assert_eq!(
        v["failed"],
        json!(0),
        "{} of {} commands failed ({} with database-already-open)",
        v["failed"],
        v["commands"],
        v["db_already_open"]
    );
}
