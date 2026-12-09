//! Append race: N processes appending to ONE asserter log.
//!
//! Real usage gives every session its own log, but two processes can
//! share a session (an agent and its sub-agent, a retried command, a
//! script reusing `SYNTHESIST_SESSION`). The original `LogWriter::append`
//! read the whole log, wrote it plus the new line to a fixed
//! `log.jsonl.tmp`, and renamed that over `log.jsonl`: concurrent appends
//! shared the temp file and each rename published a snapshot that could
//! miss the other's line. The writer now appends under a per-log lock.
//!
//! The parent re-executes this test binary in child mode
//! (`SUBSTRATE_RACE_DIR` set) N times. Children wait on a start file,
//! then each appends `SUBSTRATE_APPENDS` (default 50) claims with
//! unique ids. The parent then checks the log: every appended id must
//! be present exactly once, every line must parse, and no append may
//! have returned an error. Prints one `SUBSTRATE_RESULT` line.
//!
//! Run: `SUBSTRATE_N=7 cargo test -p nomograph-claim --release
//!       --test append_race -- --nocapture`

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nomograph_claim::log::LogWriter;
use serde_json::{Value, json};

const RACE_ENV: &str = "SUBSTRATE_RACE_DIR";
const CHILD_ENV: &str = "SUBSTRATE_RACE_CHILD";
const ASSERTER: &str = "user:local:bench:shared";

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// A production-sized claim (~1 KB) with a unique id.
fn doc(child: usize, i: usize) -> Value {
    json!({
        "@context": {"synthesist": "https://nomograph.org/synthesist/",
                     "prov": "http://www.w3.org/ns/prov#"},
        "@id": format!("synthesist:claim/race-{child:02}-{i:04}"),
        "@type": "synthesist:Discovery",
        "prov:generatedAtTime": "2026-12-09T00:00:00.000Z",
        "prov:wasAttributedTo": format!("asserter:{ASSERTER}"),
        "synthesist:finding": "x".repeat(700),
    })
}

/// Child-mode entry point. A no-op unless `SUBSTRATE_RACE_DIR` is set.
#[test]
fn child_append_burst() {
    let Ok(dir) = std::env::var(RACE_ENV) else {
        return;
    };
    let dir = Path::new(&dir);
    let child = env_usize(CHILD_ENV, 0);
    let appends = env_usize("SUBSTRATE_APPENDS", 50);
    let w = LogWriter::new(&dir.join("claims")).unwrap();
    let t = Instant::now();
    while !dir.join("go").exists() && t.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let (mut ok, mut err) = (0usize, 0usize);
    let mut first_err = String::new();
    for i in 0..appends {
        match w.append(ASSERTER, &doc(child, i)) {
            Ok(_) => ok += 1,
            Err(e) => {
                err += 1;
                if first_err.is_empty() {
                    first_err = format!("{e:#}");
                }
            }
        }
    }
    println!(
        "RACE_CHILD {}",
        json!({"ok": ok, "err": err, "first_err": first_err})
    );
}

fn race(n: usize) -> Value {
    let appends = env_usize("SUBSTRATE_APPENDS", 50);
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("claims")).unwrap();
    let kids: Vec<_> = (0..n)
        .map(|c| {
            Command::new(std::env::current_exe().unwrap())
                .args([
                    "child_append_burst",
                    "--exact",
                    "--nocapture",
                    "--test-threads",
                    "1",
                ])
                .env(RACE_ENV, tmp.path())
                .env(CHILD_ENV, c.to_string())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    // Let every child reach the start line, then release them together.
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    std::fs::write(tmp.path().join("go"), b"").unwrap();

    let (mut ok, mut err) = (0usize, 0usize);
    let mut errors: Vec<String> = Vec::new();
    for k in kids {
        let out = k.wait_with_output().unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        let line = s
            .lines()
            .find_map(|l| l.split_once("RACE_CHILD ").map(|(_, r)| r))
            .expect("child printed no result");
        let r: Value = serde_json::from_str(line).unwrap();
        ok += r["ok"].as_u64().unwrap() as usize;
        err += r["err"].as_u64().unwrap() as usize;
        let fe = r["first_err"].as_str().unwrap().to_string();
        if !fe.is_empty() && !errors.contains(&fe) {
            errors.push(fe);
        }
    }
    let wall_ms = t.elapsed().as_secs_f64() * 1000.0;

    let log = tmp.path().join("claims/user-local-bench-shared/log.jsonl");
    let body = std::fs::read_to_string(&log).unwrap_or_default();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut torn = 0usize;
    for l in body.lines() {
        match serde_json::from_str::<Value>(l) {
            Ok(v) => {
                *seen
                    .entry(v["@id"].as_str().unwrap_or_default().to_string())
                    .or_default() += 1
            }
            Err(_) => torn += 1,
        }
    }
    let lines = body.lines().count();
    let present = seen.len();
    let duplicated = seen.values().filter(|c| **c > 1).count();
    // Appends that returned Ok but whose line is not in the log.
    let lost = ok.saturating_sub(present);
    let v = json!({
        "test": "append_race",
        "n": n,
        "appends_per_process": appends,
        "attempted": n * appends,
        "append_ok": ok,
        "append_errors": err,
        "lines": lines,
        "present_ids": present,
        "lost_lines": lost,
        "torn_lines": torn,
        "duplicated_ids": duplicated,
        "wall_ms": (wall_ms * 10.0).round() / 10.0,
        "errors": errors.iter().take(3).collect::<Vec<_>>(),
    });
    println!("SUBSTRATE_RESULT {v}");
    v
}

/// One writer alone keeps every line: the check itself is sound.
#[test]
fn append_single_process_keeps_every_line() {
    let v = race(1);
    assert_eq!(v["append_errors"], json!(0), "{v}");
    assert_eq!(v["lost_lines"], json!(0), "{v}");
    assert_eq!(v["torn_lines"], json!(0), "{v}");
    assert_eq!(v["present_ids"], v["attempted"], "{v}");
}

/// Concurrent appends to one log lose nothing, tear nothing, and never
/// error just because another writer is active (substrate t3: locked
/// O_APPEND writes; the old temp+rename writer failed this).
#[test]
fn append_concurrent_processes_keep_every_line() {
    let v = race(env_usize("SUBSTRATE_N", 7));
    let bad = v["append_errors"] != json!(0)
        || v["lost_lines"] != json!(0)
        || v["torn_lines"] != json!(0)
        || v["present_ids"] != v["attempted"];
    assert!(
        !bad,
        "{} appends attempted: {} returned errors, {} returned Ok but are missing, \
         {} torn lines, {} ids present; first errors: {}",
        v["attempted"],
        v["append_errors"],
        v["lost_lines"],
        v["torn_lines"],
        v["present_ids"],
        v["errors"]
    );
}
