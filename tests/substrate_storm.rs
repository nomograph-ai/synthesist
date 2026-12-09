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
//! "Database already open", how many index rebuilds ran and how many
//! times a process reused a rebuild it waited for, and latency
//! p50/p95/max, overall and by command kind. Prints one
//! `SUBSTRATE_RESULT` line.
//!
//! Workers start together and, by default, run back to back (a stress
//! burst). `SUBSTRATE_THINK_MS` adds a per-command pause (+/-50%
//! seeded jitter) to model agents that think between commands.
//!
//! The read-your-writes variant adds, after each worker's `task done`
//! and `discovery add`, a read (`task list`, `discovery list`) that
//! must already show that write: a separate process, started after the
//! write returned, must never be served an index older than it.
//!
//! Expected: zero failures at any N. Readers share the index; a stale
//! index is rebuilt by one process while the others wait for it.
//!
//! Run: `SUBSTRATE_N=7 SUBSTRATE_ESTATE=large cargo test --release
//!       --test substrate_storm -- --nocapture`

mod substrate;

use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use substrate::estate::Rng;
use substrate::harness::{self, CmdResult, Estate};

/// A read that did not show the caller's own preceding write.
#[derive(Clone, Debug)]
struct Violation {
    worker: usize,
    what: String,
}

/// Does `task list` output show `task` as done?
fn task_is_done(list: &Value, task: &str) -> bool {
    list["tasks"].as_array().is_some_and(|ts| {
        ts.iter()
            .any(|t| t["id"] == json!(task) && t["status"] == json!("done"))
    })
}

/// Does `discovery list` output contain `finding`?
fn has_finding(list: &Value, finding: &str) -> bool {
    list["discoveries"]
        .as_array()
        .is_some_and(|ds| ds.iter().any(|d| d["finding"] == json!(finding)))
}

/// Run the storm with `n` workers x `rounds` rounds; returns all
/// results, read-your-writes violations (when `verify`) and the wall
/// time.
fn storm(
    e: &Estate,
    n: usize,
    rounds: usize,
    think_ms: u64,
    verify: bool,
) -> (Vec<CmdResult>, Vec<Violation>, f64) {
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
                let mut bad = Vec::new();
                let mut rng = Rng::new(k as u64 + 1);
                let mut step = |r: CmdResult| {
                    out.push(r.clone());
                    if think_ms > 0 {
                        // Think time with +/-50% jitter, seeded per worker.
                        let ms = think_ms / 2 + rng.range(0, think_ms as usize) as u64;
                        std::thread::sleep(Duration::from_millis(ms));
                    }
                    r
                };
                barrier.wait();
                for (r, task) in slot.tasks.iter().take(rounds).enumerate() {
                    let finding = format!("storm worker {k} round {r}: observed contention");
                    step(harness::run(&dir, None, &["status"]));
                    step(harness::run(&dir, None, &["task", "list", &ts]));
                    step(harness::run(&dir, None, &["spec", "show", &ts]));
                    step(harness::run(&dir, s, &["task", "claim", &ts, task]));
                    let done = step(harness::run(&dir, s, &["task", "done", &ts, task]));
                    if verify && done.ok {
                        let list = step(harness::run(&dir, None, &["task", "list", &ts]));
                        if list.ok && !task_is_done(&list.json(), task) {
                            bad.push(Violation {
                                worker: k,
                                what: format!("task {ts} {task} not done after task done"),
                            });
                        }
                    }
                    let add = step(harness::run(
                        &dir,
                        s,
                        &["discovery", "add", &ts, "--finding", &finding],
                    ));
                    if verify && add.ok {
                        let list = step(harness::run(&dir, None, &["discovery", "list", &ts]));
                        if list.ok && !has_finding(&list.json(), &finding) {
                            bad.push(Violation {
                                worker: k,
                                what: format!("discovery {finding:?} missing after discovery add"),
                            });
                        }
                    }
                }
                (out, bad)
            })
        })
        .collect();
    let mut all = Vec::new();
    let mut violations = Vec::new();
    for h in handles {
        let (out, bad) = h.join().unwrap();
        all.extend(out);
        violations.extend(bad);
    }
    (all, violations, harness::ms(t))
}

fn run_and_report(n: usize, verify: bool) -> (Value, Vec<Violation>) {
    let rounds = harness::env_usize("SUBSTRATE_ROUNDS", 3);
    let e = Estate::from_env();
    // Agents normally start against a built index: warm it first.
    let warm = e.run(None, &["status"]);
    assert!(warm.ok, "warm-up status failed: {}", warm.stderr);
    let think_ms = harness::env_usize("SUBSTRATE_THINK_MS", 0) as u64;
    let (rs, violations, wall) = storm(&e, n, rounds, think_ms, verify);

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
    if verify {
        v["ryw_violations"] = json!(violations.len());
    }
    harness::emit(if verify { "storm_ryw" } else { "storm" }, v.clone());
    (v, violations)
}

/// One agent alone never fails: the harness and the command sequence
/// are valid, so any failure in the concurrent run is contention.
#[test]
fn storm_single_worker_has_no_failures() {
    let (v, _) = run_and_report(1, false);
    assert_eq!(v["failed"], json!(0), "single worker failed: {v}");
}

/// Zero failures with N concurrent agents (default 7).
#[test]
fn storm_concurrent_workers_have_no_failures() {
    let n = harness::env_usize("SUBSTRATE_N", 7);
    let (v, _) = run_and_report(n, false);
    assert_eq!(
        v["failed"],
        json!(0),
        "{} of {} commands failed ({} with database-already-open): {}",
        v["failed"],
        v["commands"],
        v["db_already_open"],
        v["errors"]
    );
}

/// Under the storm, every worker's read right after its own write (a
/// new process) shows that write.
#[test]
fn storm_workers_read_their_own_writes() {
    let n = harness::env_usize("SUBSTRATE_N", 7);
    let (v, violations) = run_and_report(n, true);
    assert_eq!(v["failed"], json!(0), "commands failed: {}", v["errors"]);
    assert!(
        violations.is_empty(),
        "{} reads missed the worker's own preceding write: {:?}",
        violations.len(),
        violations
            .iter()
            .take(5)
            .map(|x| format!("w{}: {}", x.worker, x.what))
            .collect::<Vec<_>>()
    );
}
