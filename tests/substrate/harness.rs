//! Shared plumbing for the substrate harness tests: run real
//! `synthesist` processes against a generated estate, classify
//! failures, summarise latencies, and emit one-line JSON results.
//!
//! Every command runs with `--data-dir <tempdir>`, `USER=bench`,
//! `SYNTHESIST_OFFLINE=1`, and with `SYNTHESIST_DIR` /
//! `SYNTHESIST_SESSION` stripped, so nothing can reach the repo's own
//! `claims/`.
//!
//! Knobs (environment):
//! - `SUBSTRATE_ESTATE` = `small` (default) | `large`
//! - `SUBSTRATE_N`      = concurrent workers / appenders (default 7)
//! - `SUBSTRATE_ROUNDS` = storm rounds per worker (default 3)
//! - `SUBSTRATE_CYCLES` = index-growth write+read cycles (default 10)
//! - `SUBSTRATE_REPS`   = read-after-write repetitions (default 3)
//! - `SUBSTRATE_THINK_MS` = storm pause between commands (default 0)
//!
//! Results are printed as `SUBSTRATE_RESULT {json}` on stdout (run the
//! tests with `--nocapture` to see them); `scripts/substrate-bench.sh`
//! collects those lines into the baseline report.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde_json::{Value, json};

use super::estate::{self, EstateParams, Manifest};

/// Path of the `synthesist` binary cargo built for this test run.
pub fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_synthesist"))
}

/// Integer knob from the environment.
pub fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// A generated estate in a temp dir (removed on drop).
pub struct Estate {
    pub dir: tempfile::TempDir,
    pub params: EstateParams,
    pub manifest: Manifest,
    pub gen_ms: f64,
}

impl Estate {
    pub fn generate(params: EstateParams) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let t = Instant::now();
        let manifest = estate::generate(dir.path(), &params);
        let gen_ms = ms(t);
        Self {
            dir,
            params,
            manifest,
            gen_ms,
        }
    }

    pub fn from_env() -> Self {
        Self::generate(EstateParams::from_env())
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn claims(&self) -> PathBuf {
        self.dir.path().join("claims")
    }

    pub fn index_path(&self) -> PathBuf {
        self.claims().join("_index.gamma")
    }

    /// Size of `claims/_index.gamma` in bytes (0 if absent).
    pub fn index_bytes(&self) -> u64 {
        std::fs::metadata(self.index_path())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    /// Run one `synthesist` command against this estate.
    pub fn run(&self, session: Option<&str>, args: &[&str]) -> CmdResult {
        run(self.path(), session, args)
    }
}

/// Outcome of one `synthesist` process.
#[derive(Clone, Debug)]
pub struct CmdResult {
    /// Short label: the first two args (`task claim`, `status`, ...).
    pub kind: String,
    pub ok: bool,
    /// Failed with redb's "Database already open" lock error.
    pub db_open: bool,
    /// Index rebuilds this process ran (`nomograph-index: rebuild`
    /// trace lines; every harness command runs with
    /// `NOMOGRAPH_INDEX_TRACE=1`).
    pub rebuilds: usize,
    /// Times this process waited for another's rebuild and reused it
    /// instead of rebuilding (`nomograph-index: reuse`).
    pub reuses: usize,
    /// Incremental index updates this process ran (only the appended
    /// lines indexed into a copy of the index: `nomograph-index:
    /// update`).
    pub updates: usize,
    pub ms: f64,
    pub stdout: String,
    pub stderr: String,
}

impl CmdResult {
    pub fn json(&self) -> Value {
        serde_json::from_str(self.stdout.trim()).unwrap_or(Value::Null)
    }

    /// First stderr line that is not an index trace line, for reports.
    pub fn err_line(&self) -> String {
        self.stderr
            .lines()
            .find(|l| !l.starts_with(TRACE_PREFIX))
            .unwrap_or("")
            .to_string()
    }
}

/// Prefix of the substrate's index trace lines on stderr.
pub const TRACE_PREFIX: &str = "nomograph-index:";

/// Number of `nomograph-index: <event>` trace lines in `stderr`.
pub fn trace_count(stderr: &str, event: &str) -> usize {
    let tag = format!("{TRACE_PREFIX} {event} ");
    stderr.lines().filter(|l| l.starts_with(&tag)).count()
}

/// Elapsed milliseconds since `t`.
pub fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

/// Run `synthesist --data-dir <data_dir> [--session s] <args>`.
pub fn run(data_dir: &Path, session: Option<&str>, args: &[&str]) -> CmdResult {
    run_env(data_dir, session, args, &[])
}

/// [`run`] with extra environment variables.
pub fn run_env(
    data_dir: &Path,
    session: Option<&str>,
    args: &[&str],
    env: &[(&str, &str)],
) -> CmdResult {
    let mut cmd = Command::new(bin());
    cmd.current_dir(data_dir)
        .env_remove("SYNTHESIST_DIR")
        .env_remove("SYNTHESIST_SESSION")
        .env_remove("NOMOGRAPH_INDEX_WAIT_MS")
        .env("NOMOGRAPH_INDEX_TRACE", "1")
        .env("SYNTHESIST_OFFLINE", "1")
        .env("USER", estate::USER)
        .arg("--data-dir")
        .arg(data_dir);
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(s) = session {
        cmd.arg("--session").arg(s);
    }
    cmd.args(args);
    let t = Instant::now();
    let out = cmd.output().expect("spawn synthesist");
    let elapsed = ms(t);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let ok = out.status.success();
    CmdResult {
        kind: args
            .iter()
            .take(if args.len() > 1 && !args[1].contains('/') {
                2
            } else {
                1
            })
            .copied()
            .collect::<Vec<_>>()
            .join(" "),
        ok,
        db_open: !ok && is_db_open(&stderr),
        rebuilds: trace_count(&stderr, "rebuild"),
        reuses: trace_count(&stderr, "reuse"),
        updates: trace_count(&stderr, "update"),
        ms: elapsed,
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr,
    }
}

/// redb's exclusive-lock failure ("Database already open. Cannot
/// acquire lock.").
pub fn is_db_open(stderr: &str) -> bool {
    stderr.contains("Database already open") || stderr.contains("Cannot acquire lock")
}

/// Nearest-rank percentile of `xs` (unsorted ok). 0.0 for empty input.
pub fn pct(xs: &[f64], p: f64) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    let mut v = xs.to_vec();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let rank = ((p / 100.0) * v.len() as f64).ceil().max(1.0) as usize;
    v[rank.min(v.len()) - 1]
}

/// Round to 0.1 ms for compact reports.
pub fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// Latency + failure summary over a set of command results.
pub fn summarize(rs: &[CmdResult]) -> Value {
    let lat: Vec<f64> = rs.iter().map(|r| r.ms).collect();
    let failed = rs.iter().filter(|r| !r.ok).count();
    let db_open = rs.iter().filter(|r| r.db_open).count();
    let mut first_errors: Vec<String> = Vec::new();
    for r in rs.iter().filter(|r| !r.ok) {
        let l = r.err_line();
        if !first_errors.contains(&l) && first_errors.len() < 4 {
            first_errors.push(l);
        }
    }
    json!({
        "commands": rs.len(),
        "ok": rs.len() - failed,
        "failed": failed,
        "db_already_open": db_open,
        "other_failures": failed - db_open,
        "rebuilds": rs.iter().map(|r| r.rebuilds).sum::<usize>(),
        "reuses": rs.iter().map(|r| r.reuses).sum::<usize>(),
        "updates": rs.iter().map(|r| r.updates).sum::<usize>(),
        "p50_ms": r1(pct(&lat, 50.0)),
        "p95_ms": r1(pct(&lat, 95.0)),
        "max_ms": r1(pct(&lat, 100.0)),
        "errors": first_errors,
    })
}

/// Print one machine-readable result line.
pub fn emit(test: &str, mut v: Value) {
    v["test"] = json!(test);
    println!("SUBSTRATE_RESULT {}", serde_json::to_string(&v).unwrap());
}

/// Release or debug build of the binary under test (latencies differ
/// by an order of magnitude; reports say which).
pub fn profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}
