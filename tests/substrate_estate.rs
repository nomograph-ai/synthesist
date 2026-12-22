//! The synthetic estate generator writes what the CLI writes and the CLI
//! reads it back correctly.
//!
//! - `generated_lines_match_cli_write_shape`: drive the real write path
//!   (`session start`, `phase set`, `tree add`, `spec add`, `task add`,
//!   `task claim`, `task done`, `discovery add`, `session close`) in a
//!   temp dir, then rebuild every line with the generator's
//!   `build_doc` from the same props, asserter, and timestamp. Whole
//!   documents must be equal: same `@context`, same `@id` hash, same
//!   predicates, same values.
//! - `generated_estate_reads_back_through_cli`: generate an estate
//!   (`SUBSTRATE_ESTATE`, default small) and check `status`,
//!   `tree list`, `task list`, `discovery list`, `session list`
//!   against the generator's manifest.
//! - `generator_is_deterministic`: same params, byte-identical logs.

mod substrate;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use substrate::estate::{self, EstateParams};
use substrate::harness::{self, Estate};

/// Run a CLI write and return the log line it appended.
fn last_line(dir: &std::path::Path, session: &str) -> Value {
    let log = dir
        .join("claims")
        .join(format!("user-local-{}-{session}", estate::USER))
        .join("log.jsonl");
    let body = std::fs::read_to_string(log).unwrap();
    serde_json::from_str(body.lines().last().unwrap()).unwrap()
}

#[test]
fn generated_lines_match_cli_write_shape() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let s = "shape";
    let asserter = format!("user:local:{}:{s}", estate::USER);
    let ok = |r: harness::CmdResult| {
        assert!(r.ok, "{} failed: {}", r.kind, r.stderr);
    };
    ok(harness::run(d, None, &["init"]));

    // Each case: CLI args, claim type, the props the command writes,
    // and whether it supersedes the previous claim of its chain.
    let mut prev_session: Option<String> = None;
    let mut prev_phase: Option<String> = None;
    let mut prev_task: Option<String> = None;
    let cases: Vec<(Vec<&str>, &str, Value, &str)> = vec![
        (
            vec![
                "session",
                "start",
                s,
                "--tree",
                "tr",
                "--spec",
                "sp",
                "--summary",
                "shape check",
            ],
            "session",
            json!({"id": s, "tree": "tr", "spec": "sp", "summary": "shape check"}),
            "session",
        ),
        (
            vec!["phase", "set", "plan"],
            "phase",
            json!({"session_id": s, "name": "plan"}),
            "phase",
        ),
        (
            vec!["tree", "add", "tr", "--description", "a tree"],
            "tree",
            json!({"name": "tr", "description": "a tree"}),
            "",
        ),
        (
            vec![
                "spec",
                "add",
                "tr/sp",
                "--goal",
                "the goal",
                "--constraints",
                "c",
                "--decisions",
                "d",
            ],
            "spec",
            json!({"tree": "tr", "id": "sp", "goal": "the goal", "status": "active",
                   "topics": ["sp"], "constraints": "c", "decisions": "d"}),
            "",
        ),
        (
            vec![
                "task",
                "add",
                "tr/sp",
                "first task",
                "--description",
                "long text",
                "--files",
                "src/a.rs,docs/b.md",
            ],
            "task",
            json!({"tree": "tr", "spec": "sp", "id": "t1", "summary": "first task", "status": "pending",
                   "depends_on": [], "files": ["src/a.rs", "docs/b.md"], "description": "long text"}),
            "",
        ),
        (
            vec!["task", "add", "tr/sp", "second task", "--depends-on", "t1"],
            "task",
            json!({"tree": "tr", "spec": "sp", "id": "t2", "summary": "second task", "status": "pending",
                   "depends_on": ["t1"], "files": []}),
            "",
        ),
        (
            vec!["phase", "set", "agree"],
            "phase",
            json!({"session_id": s, "name": "agree"}),
            "phase",
        ),
        (
            vec!["phase", "set", "execute"],
            "phase",
            json!({"session_id": s, "name": "execute"}),
            "phase",
        ),
        (
            vec!["task", "claim", "tr/sp", "t1"],
            "task",
            json!({"tree": "tr", "spec": "sp", "id": "t1", "summary": "first task", "status": "in_progress",
                   "depends_on": [], "files": ["src/a.rs", "docs/b.md"], "description": "long text",
                   "owner": s}),
            "task",
        ),
        (
            vec!["task", "done", "tr/sp", "t1"],
            "task",
            json!({"tree": "tr", "spec": "sp", "id": "t1", "summary": "first task", "status": "done",
                   "depends_on": [], "files": ["src/a.rs", "docs/b.md"], "description": "long text",
                   "owner": s}),
            "task",
        ),
        (
            vec![
                "discovery",
                "add",
                "tr/sp",
                "--finding",
                "found it",
                "--impact",
                "high",
                "--action",
                "fixed",
                "--date",
                "2026-02-03",
            ],
            "discovery",
            json!({"tree": "tr", "spec": "sp", "id": estate::discovery_id("found it", "2026-02-03"),
                   "date": "2026-02-03", "finding": "found it", "impact": "high", "action": "fixed"}),
            "",
        ),
        (
            vec!["session", "close", s],
            "session",
            json!({"id": s, "tree": "tr", "spec": "sp", "summary": "shape check"}),
            "session",
        ),
    ];

    for (args, ty, props, chain) in cases {
        ok(harness::run(d, Some(s), &args));
        let got = last_line(d, s);
        let at = got["prov:generatedAtTime"].as_str().unwrap();
        let sup = match chain {
            "session" => prev_session.clone(),
            "phase" => prev_phase.clone(),
            "task" => prev_task.clone(),
            _ => None,
        };
        let (short, want) = estate::build_doc(ty, &props, &asserter, at, sup.as_deref());
        // Field-by-field first, for a readable failure.
        let (g, w) = (got.as_object().unwrap(), want.as_object().unwrap());
        for k in g.keys().chain(w.keys()) {
            assert_eq!(
                g.get(k),
                w.get(k),
                "field {k} differs for `{}`",
                args.join(" ")
            );
        }
        assert_eq!(got, want, "doc differs for `{}`", args.join(" "));
        match ty {
            "session" if prev_session.is_none() => prev_session = Some(short),
            "phase" => prev_phase = Some(short),
            "task" if args[2] == "tr/sp" && (args[1] != "add" || prev_task.is_none()) => {
                prev_task = Some(short)
            }
            _ => {}
        }
    }
}

#[test]
fn generated_estate_reads_back_through_cli() {
    let e = Estate::from_env();
    let m = &e.manifest;

    // Cold read: builds the index from the generated logs.
    let st = e.run(None, &["status"]);
    assert!(st.ok, "status failed: {}", st.stderr);
    let cold_ms = st.ms;
    let st = st.json();
    let want: BTreeMap<String, Value> = m
        .claim_counts
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let got: BTreeMap<String, Value> = st["claim_counts"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(got, want, "status.claim_counts");
    assert_eq!(st["total_claims"], json!(m.total_claims));

    let trees = e.run(None, &["tree", "list"]).json();
    let mut names: Vec<String> = trees["trees"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    names.sort();
    assert_eq!(names, m.trees, "tree list");

    let sessions = e.run(None, &["session", "list"]).json();
    let mut open: Vec<String> = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    open.sort();
    let mut want_open = m.open_sessions.clone();
    want_open.sort();
    assert_eq!(open, want_open, "session list (open sessions)");

    // Every spec on small; an evenly spaced sample on large.
    let keys: Vec<&String> = m.live_tasks.keys().collect();
    let step = (keys.len() / 25).max(1);
    for key in keys.iter().step_by(step) {
        let r = e.run(None, &["task", "list", key]);
        assert!(r.ok, "task list {key}: {}", r.stderr);
        let got: BTreeMap<String, String> = r.json()["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["id"].as_str().unwrap().to_string(),
                    t["status"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(&got, &m.live_tasks[*key], "task list {key}");

        let r = e.run(None, &["discovery", "list", key]);
        assert!(r.ok, "discovery list {key}: {}", r.stderr);
        let n = r.json()["discoveries"].as_array().unwrap().len();
        assert_eq!(
            n,
            m.discoveries.get(*key).copied().unwrap_or(0),
            "discovery list {key}"
        );

        let r = e.run(None, &["spec", "show", key]);
        assert!(r.ok, "spec show {key}: {}", r.stderr);
    }

    harness::emit(
        "estate",
        json!({
            "estate": e.params.name,
            "profile": harness::profile(),
            "logs": m.logs,
            "claims": m.total_claims,
            "log_bytes": m.bytes,
            "generate_ms": harness::r1(e.gen_ms),
            "cold_status_ms": harness::r1(cold_ms),
            "index_bytes": e.index_bytes(),
            "claim_counts": m.claim_counts,
        }),
    );
}

#[test]
fn generator_is_deterministic() {
    let read_all = |dir: &std::path::Path| -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for entry in std::fs::read_dir(dir.join("claims")).unwrap() {
            let p = entry.unwrap().path();
            out.insert(
                p.file_name().unwrap().to_string_lossy().into_owned(),
                std::fs::read(p.join("log.jsonl")).unwrap(),
            );
        }
        out
    };
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    estate::generate(a.path(), &EstateParams::small());
    estate::generate(b.path(), &EstateParams::small());
    assert!(
        read_all(a.path()) == read_all(b.path()),
        "same seed must give identical logs"
    );
}
