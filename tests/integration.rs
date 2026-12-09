//! Integration tests for synthesist v3 -- CLI against real claim store.
//!
//! Each test writes to a tempdir. Every command runs the release binary
//! as a subprocess so we exercise argument parsing, phase enforcement,
//! and the claim substrate end-to-end.
//!
//! The v1 integration suite (SQL schema, ATTACH merge, .synth/main.db
//! file-copy sessions) was removed in the v2 cutover (2026-04-18); see
//! `wave4_*` for migrated shape coverage and this file for the current
//! CLI contract.

use std::process::Command;

use assert_cmd::prelude::*;
use predicates::prelude::*;
use tempfile::TempDir;

fn synth(dir: &TempDir) -> Command {
    let mut cmd = Command::cargo_bin("synthesist").unwrap();
    cmd.current_dir(dir.path());
    cmd.env("SYNTHESIST_OFFLINE", "1");
    // Inherited SYNTHESIST_DIR / SYNTHESIST_SESSION from the user shell
    // would punch through current_dir() and target the real estate.
    // Strip both unconditionally; tests that need them set them back.
    cmd.env_remove("SYNTHESIST_DIR");
    cmd.env_remove("SYNTHESIST_SESSION");
    cmd
}

// -----------------------------------------------------------------------------
// Basic CLI surface
// -----------------------------------------------------------------------------

#[test]
fn test_version() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp)
        .args(["version", "--offline"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"version\":\"v"));
}

#[test]
fn test_skill_output() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["skill"]).assert().success();
}

// -----------------------------------------------------------------------------
// Init materializes claims/
// -----------------------------------------------------------------------------

#[test]
fn test_init_creates_claims_dir() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp)
        .args(["init"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"ok\":true"));
    assert!(tmp.path().join("claims").is_dir());
    // v3-native init creates an empty claims/ dir: no v2 genesis.amc or
    // config.toml. Per-asserter logs appear on first write.
    assert!(
        std::fs::read_dir(tmp.path().join("claims"))
            .unwrap()
            .next()
            .is_none(),
        "v3 init should leave claims/ empty until first write"
    );
}

// -----------------------------------------------------------------------------
// Session required for writes
// -----------------------------------------------------------------------------

#[test]
fn test_write_without_session_errors_clearly() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["tree", "add", "keaton", "--description", "x"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("session required"));
}

// -----------------------------------------------------------------------------
// Tree + spec + task happy path
// -----------------------------------------------------------------------------

#[test]
fn test_tree_spec_task_flow() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    // Phase must be `plan` to add trees/specs/tasks.
    synth(&tmp)
        .args(["--session", "s1", "phase", "set", "plan"])
        .assert()
        .success();
    synth(&tmp)
        .args([
            "--session",
            "s1",
            "tree",
            "add",
            "keaton",
            "--description",
            "k",
        ])
        .assert()
        .success();
    synth(&tmp)
        .args([
            "--session",
            "s1",
            "spec",
            "add",
            "keaton/graphs",
            "--goal",
            "g",
        ])
        .assert()
        .success();
    synth(&tmp)
        .args([
            "--session",
            "s1",
            "task",
            "add",
            "keaton/graphs",
            "first",
            "--id",
            "t1",
        ])
        .assert()
        .success();
    let listed = synth(&tmp)
        .args(["--session", "s1", "task", "list", "keaton/graphs"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(listed).unwrap();
    assert!(out.contains("\"id\":\"t1\""), "task list: {out}");
}

// -----------------------------------------------------------------------------
// Phase transitions + enforcement
// -----------------------------------------------------------------------------

#[test]
fn test_phase_transition_rules() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    // orient -> plan -> agree -> execute valid.
    synth(&tmp)
        .args(["--session", "s1", "phase", "set", "plan"])
        .assert()
        .success();
    synth(&tmp)
        .args(["--session", "s1", "phase", "set", "agree"])
        .assert()
        .success();
    synth(&tmp)
        .args(["--session", "s1", "phase", "set", "execute"])
        .assert()
        .success();
    // execute -> plan is NOT a valid transition without --force.
    synth(&tmp)
        .args(["--session", "s1", "phase", "set", "plan"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid phase transition"));
}

#[test]
fn test_phase_is_per_session() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    synth(&tmp)
        .args(["session", "start", "s2"])
        .assert()
        .success();
    synth(&tmp)
        .args(["--session", "s1", "phase", "set", "plan"])
        .assert()
        .success();
    // s2 should still be in orient despite s1 having moved.
    let s2_phase = synth(&tmp)
        .args(["--session", "s2", "phase", "show"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(s2_phase).unwrap();
    assert!(out.contains("\"phase\":\"orient\""), "s2 phase: {out}");
}

// -----------------------------------------------------------------------------
// Landscape commands moved to `lattice` -- verify migration message fires.
// -----------------------------------------------------------------------------

#[test]
fn test_stakeholder_moved_to_lattice() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["stakeholder", "list", "keaton"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("moved to `lattice`"));
}

// -----------------------------------------------------------------------------
// --data-dir flag + SYNTHESIST_DIR env resolve a remote claims/
// -----------------------------------------------------------------------------

#[test]
fn test_data_dir_flag_resolves_remote() {
    let tmp = tempfile::tempdir().unwrap();
    // Init claims at /tmp/xxx/subdir/
    let sub = tmp.path().join("subdir");
    std::fs::create_dir_all(&sub).unwrap();
    Command::cargo_bin("synthesist")
        .unwrap()
        .current_dir(&sub)
        .env("SYNTHESIST_OFFLINE", "1")
        .env_remove("SYNTHESIST_DIR")
        .env_remove("SYNTHESIST_SESSION")
        .args(["init"])
        .assert()
        .success();
    // CWD is tmp root (not sub). --data-dir points at sub/. Tree add
    // should write into subdir/claims/.
    Command::cargo_bin("synthesist")
        .unwrap()
        .current_dir(tmp.path())
        .env("SYNTHESIST_OFFLINE", "1")
        .env_remove("SYNTHESIST_DIR")
        .env_remove("SYNTHESIST_SESSION")
        .args([
            "--data-dir",
            sub.to_str().unwrap(),
            "session",
            "start",
            "s1",
        ])
        .assert()
        .success();
    // v3-native: the --data-dir flag resolves writes to the remote subdir,
    // so the claims/ store (and the session-start log) lands under `sub`.
    assert!(sub.join("claims").is_dir());
}

#[test]
fn test_synthesist_dir_env_resolves_remote() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("subdir");
    std::fs::create_dir_all(&sub).unwrap();
    Command::cargo_bin("synthesist")
        .unwrap()
        .current_dir(&sub)
        .env("SYNTHESIST_OFFLINE", "1")
        .env_remove("SYNTHESIST_DIR")
        .env_remove("SYNTHESIST_SESSION")
        .args(["init"])
        .assert()
        .success();
    // Strip first, then deliberately set SYNTHESIST_DIR for the assertion
    // that the env var actually resolves to the override path.
    Command::cargo_bin("synthesist")
        .unwrap()
        .current_dir(tmp.path())
        .env("SYNTHESIST_OFFLINE", "1")
        .env_remove("SYNTHESIST_SESSION")
        .env("SYNTHESIST_DIR", sub.to_str().unwrap())
        .args(["session", "start", "s1"])
        .assert()
        .success();
}

// -----------------------------------------------------------------------------
// Session close -- non-destructive supersession
// -----------------------------------------------------------------------------

// -----------------------------------------------------------------------------
// v1 → v2 migration helpers
// -----------------------------------------------------------------------------

#[test]
fn test_legacy_v1_db_blocks_init() {
    let tmp = tempfile::tempdir().unwrap();
    // Simulate a legacy v1 estate: `.synth/main.db` exists, no `claims/`.
    std::fs::create_dir_all(tmp.path().join(".synth")).unwrap();
    std::fs::write(tmp.path().join(".synth/main.db"), b"fake").unwrap();

    synth(&tmp)
        .args(["init"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("v1 database"))
        .stderr(predicate::str::contains("synthesist migrate v2-to-v3"))
        .stderr(predicate::str::contains("MIGRATION-v2-to-v3.md"));
    // Refused init means no claims/ should have been materialized.
    assert!(!tmp.path().join("claims").exists());
}

#[test]
fn test_legacy_v1_db_blocks_writes() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".synth")).unwrap();
    std::fs::write(tmp.path().join(".synth/main.db"), b"fake").unwrap();

    // session start is a write that goes through discover_from; should
    // bail the same way.
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("v1 database"));
}

#[test]
fn test_legacy_detection_skipped_when_claims_already_present() {
    // If claims/ exists, legacy detection must not trigger -- the user
    // has already migrated and left .synth/main.db around as a backup.
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join(".synth")).unwrap();
    std::fs::write(tmp.path().join(".synth/main.db"), b"old backup").unwrap();

    synth(&tmp).args(["init"]).assert().failure();
    // Remove the legacy db to unblock, then initialize.
    std::fs::remove_dir_all(tmp.path().join(".synth")).unwrap();
    synth(&tmp).args(["init"]).assert().success();
    // Put the backup back -- now init should succeed (it's idempotent-
    // no-op on an already-initialized estate).
    std::fs::create_dir_all(tmp.path().join(".synth")).unwrap();
    std::fs::write(tmp.path().join(".synth/main.db"), b"old backup").unwrap();
    synth(&tmp).args(["init"]).assert().success();
}

#[test]
fn test_session_merge_removed_message() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    // `session merge` was removed in v2; should exit 3 with a specific
    // migration message, not the generic "session required" bounce.
    synth(&tmp)
        .args(["session", "merge", "some-id"])
        .assert()
        .failure()
        .code(3)
        .stderr(predicate::str::contains("removed in v2"))
        .stderr(predicate::str::contains("session close"));
}

// -----------------------------------------------------------------------------
// session close (existing)
// -----------------------------------------------------------------------------

#[test]
fn test_session_close_hides_from_list() {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    synth(&tmp)
        .args(["session", "close", "s1"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"closed\":true"));
    let listed = synth(&tmp)
        .args(["session", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let out = String::from_utf8(listed).unwrap();
    assert!(out.contains("\"sessions\":[]"), "after close: {out}");
}

// -----------------------------------------------------------------------------
// graph: read-only estate projection (synthesist.graph/1)
// -----------------------------------------------------------------------------

mod graph {
    use super::*;
    use serde_json::{Value, json};
    use std::path::Path;

    /// Run `synthesist --data-dir <dir> graph <args>` and parse stdout.
    fn graph_json(dir: &Path, args: &[&str]) -> Value {
        let out = graph_cmd(dir, args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&out).expect("graph stdout is JSON")
    }

    fn graph_cmd(dir: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::cargo_bin("synthesist").unwrap();
        cmd.current_dir(dir)
            .env("SYNTHESIST_OFFLINE", "1")
            .env_remove("SYNTHESIST_DIR")
            .env_remove("SYNTHESIST_SESSION")
            .env_remove("SYNTHESIST_MANIFEST")
            .arg("--data-dir")
            .arg(dir)
            .arg("graph")
            .args(args);
        cmd
    }

    /// A JSON-LD claim line as the write path would produce it.
    fn claim(id: &str, ty: &str, at: &str, props: Value, sup: Option<&str>) -> Value {
        let mut d = json!({
            "@id": format!("synthesist:claim/{id}"),
            "@type": format!("synthesist:{ty}"),
            "prov:generatedAtTime": at,
            "prov:wasAttributedTo": "asserter:user:local:test",
        });
        for (k, v) in props.as_object().unwrap() {
            d[format!("synthesist:{k}")] = v.clone();
        }
        if let Some(s) = sup {
            d["synthesist:supersedes"] = json!(format!("synthesist:claim/{s}"));
        }
        d
    }

    fn tree(id: &str, name: &str) -> Value {
        claim(
            id,
            "Tree",
            "2026-01-01T00:00:00.000Z",
            json!({"name": name, "description": format!("{name} tree")}),
            None,
        )
    }

    fn spec(id: &str, tree: &str, spec: &str, status: &str) -> Value {
        claim(
            id,
            "Spec",
            "2026-01-01T00:00:01.000Z",
            json!({"tree": tree, "id": spec, "goal": format!("goal of {spec}"), "status": status, "topics": [spec]}),
            None,
        )
    }

    fn task(id: &str, tree: &str, spec: &str, tid: &str, status: &str, deps: &[&str]) -> Value {
        claim(
            id,
            "Task",
            "2026-01-01T00:00:02.000Z",
            json!({"tree": tree, "spec": spec, "id": tid, "summary": format!("do {tid}"),
                   "status": status, "dependsOn": deps, "files": []}),
            None,
        )
    }

    /// Write raw log lines (one asserter) into `<dir>/claims/`.
    fn write_log(dir: &Path, asserter: &str, docs: &[Value]) {
        let d = dir.join("claims").join(asserter);
        std::fs::create_dir_all(&d).unwrap();
        let body: String = docs.iter().map(|v| format!("{v}\n")).collect();
        std::fs::write(d.join("log.jsonl"), body).unwrap();
    }

    fn node<'a>(doc: &'a Value, id: &str) -> &'a Value {
        doc["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == id)
            .unwrap_or_else(|| panic!("node {id} missing in {doc}"))
    }

    fn node_ids(doc: &Value) -> Vec<String> {
        doc["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["id"].as_str().unwrap().to_string())
            .collect()
    }

    fn edges(doc: &Value, kind: &str) -> Vec<(String, String)> {
        doc["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == kind)
            .map(|e| {
                (
                    e["source"].as_str().unwrap().to_string(),
                    e["target"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn e(s: &str, t: &str) -> (String, String) {
        (s.to_string(), t.to_string())
    }

    /// tree `p`, spec `p/s` with t1 done, t2 pending<-t1, t3 pending<-t2
    /// (human gate), t4 cancelled, t10 pending; spec `p/old` draft.
    fn standard(dir: &Path) {
        let mut t3 = task("c3", "p", "s", "t3", "pending", &["t2"]);
        t3["synthesist:gate"] = json!("human");
        t3["synthesist:description"] = json!("Wire the OAuth callback");
        write_log(
            dir,
            "user-local-test",
            &[
                tree("a1", "p"),
                spec("b1", "p", "s", "active"),
                spec("b2", "p", "old", "draft"),
                task("c1", "p", "s", "t1", "done", &[]),
                task("c2", "p", "s", "t2", "pending", &["t1"]),
                t3,
                task("c4", "p", "s", "t4", "cancelled", &[]),
                task("c10", "p", "s", "t10", "pending", &[]),
                task("c11", "p", "old", "t1", "pending", &[]),
            ],
        );
    }

    #[test]
    fn empty_estate_is_a_valid_document() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("claims")).unwrap();
        let doc = graph_json(tmp.path(), &[]);
        assert_eq!(doc["schema"], "synthesist.graph/1");
        assert_eq!(doc["counts"]["nodes"], 0);
        assert_eq!(doc["nodes"], json!([]));
        assert_eq!(doc["edges"], json!([]));
        assert_eq!(doc["estate"]["claims"], 0);
        assert_eq!(doc["edge_kinds"]["depends_on"], "prerequisite->dependent");
        assert!(doc["generated_at"].as_str().unwrap().ends_with('Z'));
    }

    #[test]
    fn no_estate_fails_without_creating_one() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cmd = Command::cargo_bin("synthesist").unwrap();
        cmd.current_dir(tmp.path())
            .env("SYNTHESIST_OFFLINE", "1")
            .env_remove("SYNTHESIST_DIR")
            .env_remove("SYNTHESIST_SESSION")
            .env_remove("SYNTHESIST_MANIFEST")
            .arg("graph")
            .assert()
            .failure()
            .stderr(predicate::str::contains("no synthesist estate found"));
        assert!(!tmp.path().join("claims").exists(), "graph must not init");
        assert_eq!(
            std::fs::read_dir(tmp.path()).unwrap().count(),
            0,
            "graph creates nothing at all in an empty directory"
        );
    }

    /// Scope guard: only `graph` uses the non-creating estate lookup
    /// before dispatch. Other commands keep the lookup that initialises
    /// `claims/` when none exists, which `overlay run` relies on in a
    /// fresh directory.
    #[test]
    fn non_graph_commands_keep_the_creating_pre_dispatch_lookup() {
        let tmp = tempfile::tempdir().unwrap();
        synth(&tmp)
            .env_remove("SYNTHESIST_MANIFEST")
            .args(["overlay", "run", "plan-at-risk"])
            .assert()
            .success();
        assert!(tmp.path().join("claims").is_dir());
    }

    #[test]
    fn cli_built_estate_projects_live_heads_without_session_or_index() {
        let tmp = tempfile::tempdir().unwrap();
        let s = |args: &[&str]| {
            synth(&tmp)
                .args(["--session", "s1"])
                .args(args)
                .assert()
                .success();
        };
        synth(&tmp).args(["init"]).assert().success();
        synth(&tmp)
            .args(["session", "start", "s1"])
            .assert()
            .success();
        s(&["phase", "set", "plan"]);
        s(&["tree", "add", "web", "--description", "the web"]);
        s(&["spec", "add", "web/login", "--goal", "Ship login"]);
        s(&["task", "add", "web/login", "first", "--id", "t1"]);
        s(&[
            "task",
            "add",
            "web/login",
            "second",
            "--id",
            "t2",
            "--depends-on",
            "t1",
        ]);
        s(&[
            "task",
            "add",
            "web/login",
            "gated",
            "--id",
            "t3",
            "--depends-on",
            "t2",
            "--gate",
            "human",
        ]);

        // Works in PLAN without a session.
        let doc = graph_json(tmp.path(), &[]);
        assert_eq!(node(&doc, "task:web/login/t1")["ready"], true);
        assert_eq!(node(&doc, "task:web/login/t2")["ready"], false);
        let plan_iri = node(&doc, "task:web/login/t1")["claim_iri"].clone();

        s(&["phase", "set", "agree"]);
        s(&["phase", "set", "execute"]);
        s(&["task", "claim", "web/login", "t1"]);
        let claimed = graph_json(tmp.path(), &[]);
        let t1 = node(&claimed, "task:web/login/t1");
        assert_eq!(t1["status"], "in_progress");
        assert_eq!(t1["owner"], "s1");
        s(&["task", "done", "web/login", "t1"]);

        // Delete the index, then make sure graph does not recreate it.
        let gamma = tmp.path().join("claims").join("_view.gamma");
        let _ = std::fs::remove_file(&gamma);
        let _ = std::fs::remove_dir_all(&gamma);
        let doc = graph_json(tmp.path(), &[]);
        assert!(!gamma.exists(), "graph must not create the gamma index");

        let t1 = node(&doc, "task:web/login/t1");
        assert_eq!(t1["status"], "done");
        assert_ne!(t1["claim_iri"], plan_iri, "claim_iri is the live head");
        assert!(t1.get("conflict").is_none(), "superseded claims excluded");
        assert_eq!(node(&doc, "task:web/login/t2")["ready"], true);
        let t3 = node(&doc, "task:web/login/t3");
        assert_eq!(t3["gated"], true);
        assert_eq!(t3["gate"], "human");
        assert_eq!(t3["blocked_by"], json!(["task:web/login/t2"]));
        assert_eq!(doc["counts"]["by_kind"]["task"], 3);
        assert_eq!(
            edges(&doc, "depends_on"),
            vec![
                e("task:web/login/t1", "task:web/login/t2"),
                e("task:web/login/t2", "task:web/login/t3")
            ]
        );
    }

    #[test]
    fn structure_order_rollup_and_dependency_direction() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let doc = graph_json(tmp.path(), &[]);
        assert_eq!(
            node_ids(&doc),
            vec![
                "tree:p",
                "spec:p/old",
                "spec:p/s",
                "task:p/old/t1",
                "task:p/s/t1",
                "task:p/s/t2",
                "task:p/s/t3",
                "task:p/s/t4",
                "task:p/s/t10",
            ]
        );
        assert!(edges(&doc, "depends_on").contains(&e("task:p/s/t1", "task:p/s/t2")));
        assert!(edges(&doc, "contains").contains(&e("tree:p", "spec:p/s")));
        assert!(edges(&doc, "contains").contains(&e("spec:p/s", "task:p/s/t10")));

        let s = node(&doc, "spec:p/s");
        assert_eq!(s["parent"], "tree:p");
        assert_eq!(s["effective_state"], "active");
        assert_eq!(s["outcome"], Value::Null);
        assert_eq!(
            s["rollup"],
            json!({"total": 5, "by_status": {"cancelled": 1, "done": 1, "pending": 3},
                   "ready": 2, "gated": 1, "done_ratio": 0.25})
        );
        assert_eq!(node(&doc, "tree:p")["rollup"]["total"], 6);
        assert_eq!(node(&doc, "tree:p")["status"], "active");
        let t3 = node(&doc, "task:p/s/t3");
        assert_eq!(t3["ready"], false);
        assert_eq!(t3["gated"], true);
        assert_eq!(t3["parent"], "spec:p/s");
        assert_eq!(t3["label"], "do t3");
        assert!(t3.get("detail").is_none());
        assert!(t3.get("match").is_none());
    }

    #[test]
    fn each_filter_alone_and_combined() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let dir = tmp.path();
        let ids = |args: &[&str]| node_ids(&graph_json(dir, args));

        assert_eq!(
            ids(&["--spec", "p/old"]),
            vec!["tree:p", "spec:p/old", "task:p/old/t1"]
        );
        assert_eq!(ids(&["--tree", "nope"]), Vec::<String>::new());
        assert_eq!(
            ids(&["--spec-status", "draft"]),
            vec!["tree:p", "spec:p/old", "task:p/old/t1"]
        );
        assert_eq!(
            ids(&["--ready", "--no-ghosts"]),
            vec![
                "tree:p",
                "spec:p/old",
                "spec:p/s",
                "task:p/old/t1",
                "task:p/s/t2",
                "task:p/s/t10"
            ]
        );
        assert_eq!(
            ids(&["--gated", "--no-ghosts"]),
            vec!["tree:p", "spec:p/s", "task:p/s/t3"]
        );
        assert_eq!(
            ids(&["--task-status", "done,cancelled", "--no-ghosts"]),
            vec!["tree:p", "spec:p/s", "task:p/s/t1", "task:p/s/t4"]
        );
        // Combined: AND.
        assert_eq!(
            ids(&["--spec-status", "active", "--ready", "--no-ghosts"]),
            vec!["tree:p", "spec:p/s", "task:p/s/t2", "task:p/s/t10"]
        );
        let doc = graph_json(dir, &["--tree", "p", "--ready", "--spec", "p/s"]);
        assert_eq!(doc["filters"]["tree"], json!(["p"]));
        assert_eq!(doc["filters"]["ready"], true);
        assert_eq!(doc["filters"]["search"], Value::Null);
        assert_eq!(doc["filters"]["task_status"], json!([]));
    }

    #[test]
    fn ghosts_one_hop_and_rollup_unaffected_by_filters() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let doc = graph_json(tmp.path(), &["--spec", "p/s", "--ready"]);
        // t2 is ready; t1 (its prerequisite) and t3 (its dependent) are ghosts.
        let t1 = node(&doc, "task:p/s/t1");
        assert_eq!(t1["ghost"], "filtered");
        assert_eq!(t1["status"], "done");
        assert_eq!(node(&doc, "task:p/s/t3")["ghost"], "filtered");
        assert_eq!(doc["counts"]["ghosts"], 2);
        assert!(edges(&doc, "depends_on").contains(&e("task:p/s/t2", "task:p/s/t3")));
        // Full-task-set rollup despite the filter.
        assert_eq!(node(&doc, "spec:p/s")["rollup"]["total"], 5);

        let no = graph_json(tmp.path(), &["--spec", "p/s", "--ready", "--no-ghosts"]);
        assert_eq!(no["counts"]["ghosts"], 0);
        assert!(edges(&no, "depends_on").is_empty());
        assert_eq!(node(&no, "spec:p/s")["rollup"]["total"], 5);
    }

    #[test]
    fn invalid_status_values_name_accepted_values() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        graph_cmd(tmp.path(), &["--task-status", "pending,shipped"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("shipped"))
            .stderr(predicate::str::contains("in_progress"));
        graph_cmd(tmp.path(), &["--spec-status", "completed"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("draft, active, done, superseded"));
        graph_cmd(tmp.path(), &["--spec", "nospec"])
            .assert()
            .failure();
    }

    #[test]
    fn search_highlight_filter_and_discoveries() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        write_log(
            tmp.path(),
            "user-local-other",
            &[claim(
                "d1",
                "Discovery",
                "2026-01-02T00:00:00.000Z",
                json!({"tree": "p", "spec": "old", "id": "d-1", "date": "2026-01-02",
                       "finding": "The oauth token expires early", "impact": "logins fail"}),
                None,
            )],
        );
        let dir = tmp.path();

        let hl = graph_json(dir, &["--search", "OAUTH"]);
        assert_eq!(hl["counts"]["nodes"], 9, "highlight keeps every node");
        assert_eq!(
            node(&hl, "task:p/s/t3")["match"],
            json!({"matched": true, "fields": ["description"]})
        );
        assert_eq!(node(&hl, "task:p/s/t1")["match"]["matched"], false);
        // Discoveries are not searched unless included.
        assert_eq!(node(&hl, "spec:p/old")["match"]["matched"], false);

        let f = graph_json(
            dir,
            &[
                "--search",
                "oauth",
                "--search-mode",
                "filter",
                "--no-ghosts",
            ],
        );
        assert_eq!(node_ids(&f), vec!["tree:p", "spec:p/s", "task:p/s/t3"]);
        assert_eq!(
            node(&f, "spec:p/s")["match"]["matched"],
            false,
            "ancestor kept, not matched"
        );

        let fg = graph_json(dir, &["--search", "oauth", "--search-mode", "filter"]);
        assert_eq!(node(&fg, "task:p/s/t2")["ghost"], "filtered");
        assert!(node(&fg, "task:p/s/t2").get("match").is_none());

        let d = graph_json(
            dir,
            &[
                "--search",
                "oauth",
                "--search-mode",
                "filter",
                "--include",
                "discoveries",
                "--no-ghosts",
            ],
        );
        assert_eq!(
            node_ids(&d),
            vec![
                "tree:p",
                "spec:p/old",
                "spec:p/s",
                "task:p/s/t3",
                "disc:p/old/d-1"
            ]
        );
        assert_eq!(
            node(&d, "spec:p/old")["match"]["fields"],
            json!(["discovery:d-1/finding"])
        );
        let disc = node(&d, "disc:p/old/d-1");
        assert_eq!(disc["parent"], "spec:p/old");
        assert_eq!(disc["date"], "2026-01-02");
        assert_eq!(disc["match"]["fields"], json!(["finding"]));
        assert!(edges(&d, "contains").contains(&e("spec:p/old", "disc:p/old/d-1")));
        assert_eq!(node(&d, "spec:p/old")["discovery_count"], 1);
    }

    /// Trees alpha (spec x: pending t1) and beta (spec betaspec: done t1).
    fn alpha_beta(dir: &Path, beta_status: &str) {
        write_log(
            dir,
            "user-local-test",
            &[
                tree("a1", "alpha"),
                claim(
                    "a2",
                    "Tree",
                    "2026-01-01T00:00:00.000Z",
                    json!({"name": "beta", "status": beta_status}),
                    None,
                ),
                spec("b1", "alpha", "x", "active"),
                spec("b2", "beta", "betaspec", "active"),
                task("c1", "alpha", "x", "t1", "pending", &[]),
                task("c2", "beta", "betaspec", "t1", "done", &[]),
            ],
        );
    }

    #[test]
    fn search_filter_ands_with_other_filters() {
        let tmp = tempfile::tempdir().unwrap();
        alpha_beta(tmp.path(), "active");
        let dir = tmp.path();
        let f = ["--search", "beta", "--search-mode", "filter"];
        let by_spec = graph_json(dir, &[&["--spec", "alpha/x"][..], &f].concat());
        assert_eq!(by_spec["nodes"], json!([]), "{by_spec}");
        let ready = graph_json(dir, &[&["--ready"][..], &f].concat());
        assert!(
            !node_ids(&ready).contains(&"spec:beta/betaspec".to_string()),
            "{ready}"
        );
        assert!(!node_ids(&ready).contains(&"tree:beta".to_string()));
        // Without the other filter the same search keeps beta.
        let alone = graph_json(dir, &f);
        assert!(node_ids(&alone).contains(&"spec:beta/betaspec".to_string()));
    }

    #[test]
    fn explicit_tree_or_spec_selects_a_closed_tree() {
        let tmp = tempfile::tempdir().unwrap();
        alpha_beta(tmp.path(), "closed");
        let dir = tmp.path();
        assert!(!node_ids(&graph_json(dir, &[])).contains(&"tree:beta".to_string()));
        let t = graph_json(dir, &["--tree", "beta"]);
        assert_eq!(
            node_ids(&t),
            vec!["tree:beta", "spec:beta/betaspec", "task:beta/betaspec/t1"]
        );
        assert_eq!(node(&t, "tree:beta")["status"], "closed");
        let s = graph_json(dir, &["--spec", "beta/betaspec"]);
        assert!(node_ids(&s).contains(&"task:beta/betaspec/t1".to_string()));
    }

    #[test]
    fn supersession_across_logs_in_either_read_order() {
        // `a-new` sorts (and is read) before `b-old`, so the superseding
        // claim is seen before the claim it supersedes.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        write_log(
            dir,
            "b-old",
            &[tree("a1", "p"), task("c1", "p", "s", "t1", "pending", &[])],
        );
        let mut newer = task("c2", "p", "s", "t1", "done", &[]);
        newer["synthesist:supersedes"] = json!("synthesist:claim/c1");
        newer["prov:generatedAtTime"] = json!("2026-01-03T00:00:00.000Z");
        write_log(dir, "a-new", &[newer]);
        let doc = graph_json(dir, &[]);
        let t1 = node(&doc, "task:p/s/t1");
        assert_eq!(t1["status"], "done");
        assert_eq!(t1["claim_iri"], "synthesist:claim/c2");
        assert!(t1.get("conflict").is_none(), "{t1}");
        assert_eq!(doc["counts"]["anomalies"]["conflict_nodes"], 0);
    }

    #[test]
    fn repeated_claim_id_is_not_a_conflict() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let t1 = task("c1", "p", "s", "t1", "pending", &[]);
        // Repeated within one log and copied into a second log.
        write_log(dir, "user-a", &[tree("a1", "p"), t1.clone(), t1.clone()]);
        write_log(dir, "user-b", &[t1]);
        let doc = graph_json(dir, &[]);
        let n = node(&doc, "task:p/s/t1");
        assert!(n.get("conflict").is_none(), "{n}");
        assert!(n.get("claim_iris").is_none(), "{n}");
        assert_eq!(doc["counts"]["anomalies"]["conflict_nodes"], 0);
        assert_eq!(doc["estate"]["claims"], 4, "every parsed line is counted");
    }

    #[test]
    fn directory_named_log_jsonl_terminates_and_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::create_dir_all(dir.join("claims/a-broken/log.jsonl")).unwrap();
        write_log(dir, "b-fine", &[tree("a1", "p")]);
        let out = assert_cmd::Command::from_std(graph_cmd(dir, &[]))
            .timeout(std::time::Duration::from_secs(30))
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["estate"]["unreadable_logs"], 1);
        assert_eq!(doc["estate"]["asserters"], 1);
        assert!(node_ids(&doc).contains(&"tree:p".to_string()));
    }

    #[test]
    fn search_text_is_trimmed_and_search_mode_needs_search() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let dir = tmp.path();
        let padded = graph_json(dir, &["--search", "  oauth\t", "--search-mode", "filter"]);
        assert!(node_ids(&padded).contains(&"task:p/s/t3".to_string()));
        graph_cmd(dir, &["--search-mode", "filter"])
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "--search-mode has no effect without --search",
            ));
        graph_cmd(dir, &["--search", "   "])
            .assert()
            .failure()
            .stderr(predicate::str::contains("--search requires non-empty text"));
    }

    fn graph_out(dir: &Path, args: &[&str]) -> String {
        let out = graph_cmd(dir, args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn output_writes_the_file_and_prints_a_receipt() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let target = tmp.path().join("graph.html");
        let stdout = graph_out(
            tmp.path(),
            &["--format", "html", "--output", target.to_str().unwrap()],
        );
        let receipt: Value = serde_json::from_str(&stdout).unwrap();
        let written = std::fs::read_to_string(&target).unwrap();
        assert_eq!(receipt["format"], "html");
        assert_eq!(receipt["opened"], false);
        assert_eq!(receipt["bytes"], written.len());
        assert!(written.starts_with("<!DOCTYPE html>"));
        assert!(written.contains("task:p/s/t3"));
    }

    #[test]
    fn open_requires_output_and_unwritable_output_fails() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        graph_cmd(tmp.path(), &["--format", "html", "--open"])
            .assert()
            .failure();
        let missing = tmp.path().join("no-such-dir").join("g.html");
        graph_cmd(tmp.path(), &["--output", missing.to_str().unwrap()])
            .assert()
            .failure();
        assert!(!missing.exists());
    }

    #[test]
    fn format_html_is_one_offline_page_with_detail() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let html = graph_out(tmp.path(), &["--format", "html"]);
        assert!(html.starts_with("<!DOCTYPE html>"));
        // The SVG namespace name is an identifier, not a fetch.
        let lower = html
            .to_ascii_lowercase()
            .replace("\"http://www.w3.org/2000/svg\"", "");
        assert!(!lower.contains("http://") && !lower.contains("https://"));
        assert!(!lower.contains("<script src") && !lower.contains("<link"));
        assert!(html.contains("Content-Security-Policy"));
        let open = "<script id=\"graph-data\" type=\"application/json\">";
        let start = html.find(open).unwrap() + open.len();
        let end = start + html[start..].find("</script>").unwrap();
        let doc: Value = serde_json::from_str(&html[start..end]).unwrap();
        assert_eq!(doc["schema"], "synthesist.graph/1");
        assert_eq!(doc["counts"]["nodes"], 9);
        // --format html implies --detail (the panel and search need it).
        assert_eq!(
            node(&doc, "task:p/s/t3")["detail"]["description"],
            "Wire the OAuth callback"
        );
        assert!(html.contains("id=\"task:p/s/t10\""), "noscript outline");
    }

    #[test]
    fn format_dot_and_mermaid() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let dot = graph_out(tmp.path(), &["--format", "dot"]);
        assert!(dot.starts_with("digraph \"synthesist\" {") && dot.trim_end().ends_with('}'));
        assert!(dot.contains(r#""task:p/s/t1" -> "task:p/s/t2""#));
        assert_eq!(dot.matches('{').count(), dot.matches('}').count());
        let filtered = graph_out(tmp.path(), &["--format", "dot", "--spec", "p/old"]);
        assert!(
            !filtered.contains("task:p/s/t1"),
            "dot emits only the selection"
        );

        let mm = graph_out(tmp.path(), &["--format", "mermaid"]);
        assert!(mm.starts_with("flowchart LR"));
        assert!(mm.contains(" --> "));
        assert!(mm.contains("classDef done"));
    }

    #[test]
    fn format_mermaid_refuses_large_selections() {
        let tmp = tempfile::tempdir().unwrap();
        let mut docs = vec![tree("a1", "p")];
        for i in 0..101 {
            docs.push(task(
                &format!("c{i}"),
                "p",
                "s",
                &format!("t{i}"),
                "pending",
                &[],
            ));
        }
        write_log(tmp.path(), "user-local-test", &docs);
        graph_cmd(tmp.path(), &["--format", "mermaid"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("limited to 100 task nodes"))
            .stderr(predicate::str::contains("--spec"));
        // Narrowed below the limit it renders.
        graph_cmd(
            tmp.path(),
            &[
                "--format",
                "mermaid",
                "--search",
                "do t1",
                "--search-mode",
                "filter",
            ],
        )
        .assert()
        .success();
        graph_cmd(tmp.path(), &["--format", "svg"])
            .assert()
            .failure()
            .stderr(
                predicate::str::contains("json, html, dot, mermaid")
                    .or(predicate::str::contains("possible values")),
            );
    }

    #[test]
    fn detail_on_and_off() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let off = graph_json(tmp.path(), &[]);
        assert!(
            off["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .all(|n| n.get("detail").is_none())
        );
        let on = graph_json(tmp.path(), &["--detail"]);
        assert_eq!(
            node(&on, "task:p/s/t3")["detail"],
            json!({"description": "Wire the OAuth callback", "files": [], "acceptance": []})
        );
        assert_eq!(node(&on, "spec:p/s")["detail"]["goal"], "goal of s");
        assert_eq!(
            node(&on, "tree:p")["detail"],
            json!({"description": "p tree"})
        );
    }

    #[test]
    fn dirty_data_conflicts_implicit_dangling_cycles_unparsed() {
        let tmp = tempfile::tempdir().unwrap();
        let mut docs = vec![
            tree("a1", "p"),
            tree("a2", "p"),
            spec("b1", "p", "s", "active"),
            // Duplicate live heads for p/s/t1 (no supersession between them).
            task("c1", "p", "s", "t1", "pending", &[]),
            claim(
                "c1b",
                "Task",
                "2026-03-01T00:00:00.000Z",
                json!({"tree": "p", "spec": "s", "id": "t1", "summary": "newer", "status": "done"}),
                None,
            ),
            task("c2", "p", "s", "t2", "pending", &["t2"]),
            task("c3", "p", "s", "t3", "pending", &["t4"]),
            task("c4", "p", "s", "t4", "pending", &["t3"]),
            task("c5", "p", "s", "t5", "pending", &["ghost-id", ""]),
            // Tasks whose spec and tree have no claims.
            task("c6", "q", "orphan", "t1", "pending", &[]),
        ];
        docs.push(tree("a3", "closed-one"));
        docs.push(claim(
            "a4",
            "Tree",
            "2026-02-01T00:00:00.000Z",
            json!({"name": "closed-one", "status": "closed"}),
            Some("a3"),
        ));
        docs.push(task("c7", "closed-one", "x", "t1", "pending", &[]));
        write_log(tmp.path(), "user-local-test", &docs);
        // Unparsed lines: a git conflict marker and broken JSON.
        let log = tmp.path().join("claims/user-local-test/log.jsonl");
        let mut body = std::fs::read_to_string(&log).unwrap();
        body.push_str("<<<<<<< HEAD\n{\"@id\": broken\n");
        std::fs::write(&log, body).unwrap();

        let doc = graph_json(tmp.path(), &[]);
        assert_eq!(doc["estate"]["unparsed_lines"], 2);
        assert_eq!(doc["estate"]["ignored_empty_deps"], 1);
        assert_eq!(doc["estate"]["asserters"], 1);

        let t1 = node(&doc, "task:p/s/t1");
        assert_eq!(t1["conflict"], true);
        assert_eq!(t1["status"], "done", "latest generatedAtTime wins");
        assert_eq!(
            t1["claim_iris"],
            json!(["synthesist:claim/c1", "synthesist:claim/c1b"])
        );
        let tp = node(&doc, "tree:p");
        assert_eq!(tp["duplicate"], true);
        assert_eq!(tp["claim_iris"].as_array().unwrap().len(), 2);

        let orphan = node(&doc, "spec:q/orphan");
        assert_eq!(orphan["implicit"], true);
        assert_eq!(orphan["status"], Value::Null);
        assert_eq!(node(&doc, "tree:q")["implicit"], true);
        assert_eq!(node(&doc, "task:q/orphan/t1")["parent"], "spec:q/orphan");

        let ghost = node(&doc, "task:p/s/ghost-id");
        assert_eq!(ghost["ghost"], "missing");
        let dangling: Vec<&Value> = doc["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["dangling"] == true)
            .collect();
        assert_eq!(dangling.len(), 1);
        assert_eq!(dangling[0]["target"], "task:p/s/t5");

        let cyc: Vec<(String, String)> = doc["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["cycle"] == true)
            .map(|e| {
                (
                    e["source"].as_str().unwrap().to_string(),
                    e["target"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert_eq!(
            cyc,
            vec![
                e("task:p/s/t2", "task:p/s/t2"),
                e("task:p/s/t3", "task:p/s/t4"),
                e("task:p/s/t4", "task:p/s/t3")
            ]
        );
        for t in ["task:p/s/t2", "task:p/s/t3", "task:p/s/t4"] {
            assert_eq!(node(&doc, t)["ready"], false);
            assert_eq!(node(&doc, t)["cycle"], true);
        }
        let a = &doc["counts"]["anomalies"];
        assert_eq!(a["conflict_nodes"], 1);
        assert_eq!(a["implicit_specs"], 1);
        assert_eq!(a["cycle_edges"], 3);

        // Closed tree hidden by default, shown on request.
        assert!(!node_ids(&doc).contains(&"tree:closed-one".to_string()));
        let with_closed = graph_json(tmp.path(), &["--include", "closed-trees"]);
        assert_eq!(node(&with_closed, "tree:closed-one")["status"], "closed");
        assert!(node_ids(&with_closed).contains(&"task:closed-one/x/t1".to_string()));
    }

    #[test]
    fn outcome_and_campaign_relations() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        write_log(
            tmp.path(),
            "user-local-other",
            &[
                claim(
                    "o1",
                    "Outcome",
                    "2026-02-01T00:00:00.000Z",
                    json!({"tree": "p", "spec": "old", "status": "deferred"}),
                    None,
                ),
                claim(
                    "o2",
                    "Outcome",
                    "2026-02-02T00:00:00.000Z",
                    json!({"tree": "p", "spec": "old", "status": "superseded_by", "linkedSpec": "p/s", "note": "absorbed"}),
                    None,
                ),
                claim(
                    "k1",
                    "Campaign",
                    "2026-02-03T00:00:00.000Z",
                    json!({"tree": "p", "spec": "s", "kind": "active", "title": "Login", "blockedBy": ["old"]}),
                    None,
                ),
            ],
        );
        let doc = graph_json(tmp.path(), &[]);
        let old = node(&doc, "spec:p/old");
        assert_eq!(old["effective_state"], "superseded_by");
        assert_eq!(old["status"], "draft");
        assert_eq!(
            old["outcome"],
            json!({"status": "superseded_by", "note": "absorbed", "linked_spec": "p/s",
                   "linked_spec_id": "spec:p/s"})
        );
        assert_eq!(
            node(&doc, "spec:p/s")["campaign"],
            json!({"kind": "active", "title": "Login"})
        );
        assert_eq!(
            edges(&doc, "superseded_by"),
            vec![e("spec:p/old", "spec:p/s")]
        );
        assert_eq!(edges(&doc, "blocked_by"), vec![e("spec:p/old", "spec:p/s")]);
    }

    #[test]
    fn node_ids_percent_encode_reserved_characters() {
        let tmp = tempfile::tempdir().unwrap();
        write_log(
            tmp.path(),
            "user-local-test",
            &[task("c1", "my tree", "a:b", "t#1", "pending", &["x/y"])],
        );
        let doc = graph_json(tmp.path(), &[]);
        let t = node(&doc, "task:my%20tree/a%3Ab/t%231");
        assert_eq!(t["parent"], "spec:my%20tree/a%3Ab");
        assert_eq!(t["task_id"], "t#1");
        assert_eq!(node(&doc, "task:my%20tree/a%3Ab/x%2Fy")["ghost"], "missing");
        assert_eq!(node(&doc, "tree:my%20tree")["label"], "my tree");
    }

    #[test]
    fn output_is_deterministic_apart_from_generated_at() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let run = || {
            let out = graph_cmd(tmp.path(), &["--detail", "--search", "t"])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone();
            let mut v: Value = serde_json::from_slice(&out).unwrap();
            v["generated_at"] = Value::Null;
            serde_json::to_string(&v).unwrap()
        };
        let raw = |args: &[&str]| {
            graph_cmd(tmp.path(), args)
                .assert()
                .success()
                .get_output()
                .stdout
                .clone()
        };
        assert_eq!(run(), run());
        // Byte-level: only the generated_at value may differ.
        let (a, b) = (
            String::from_utf8(raw(&[])).unwrap(),
            String::from_utf8(raw(&[])).unwrap(),
        );
        let strip = |s: &str| {
            let i = s.find("\"generated_at\":\"").unwrap() + 16;
            let j = i + s[i..].find('"').unwrap();
            format!("{}{}", &s[..i], &s[j..])
        };
        assert_eq!(strip(&a), strip(&b));
    }

    #[test]
    fn graph_leaves_the_estate_byte_identical() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        let snapshot = || {
            let mut v: Vec<(String, Vec<u8>)> = Vec::new();
            for entry in walk(&tmp.path().join("claims")) {
                v.push((entry.display().to_string(), std::fs::read(&entry).unwrap()));
            }
            v.sort();
            v
        };
        let before = snapshot();
        graph_json(
            tmp.path(),
            &["--detail", "--include", "discoveries,closed-trees"],
        );
        assert_eq!(before, snapshot());
        assert!(!tmp.path().join("claims/_view.gamma").exists());
    }

    fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    // ---------------------------------------------------------------
    // Cross-check: the graph and the rest of the CLI agree on liveness.
    // ---------------------------------------------------------------

    type Row = (String, String, String, String);

    /// Run a CLI command against `dir` (always with --data-dir).
    fn cli(dir: &Path, args: &[&str]) -> Value {
        let mut cmd = Command::cargo_bin("synthesist").unwrap();
        let out = cmd
            .current_dir(dir)
            .env("SYNTHESIST_OFFLINE", "1")
            .env_remove("SYNTHESIST_DIR")
            .env_remove("SYNTHESIST_SESSION")
            .env_remove("SYNTHESIST_MANIFEST")
            .arg("--data-dir")
            .arg(dir)
            .args(args)
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&out).unwrap_or(Value::Null)
    }

    /// (tree, spec, task id, status) of every live task head `task list`
    /// reports, over every spec `spec list` reports in every tree
    /// `tree list --include-closed` reports.
    fn cli_task_rows(dir: &Path) -> Vec<Row> {
        let mut rows = Vec::new();
        let trees = cli(dir, &["tree", "list", "--include-closed"]);
        let mut specs = std::collections::BTreeSet::new();
        for t in trees["trees"].as_array().unwrap() {
            let tree = t["name"].as_str().unwrap();
            for s in cli(dir, &["spec", "list", tree])["specs"]
                .as_array()
                .unwrap()
            {
                specs.insert((tree.to_string(), s["id"].as_str().unwrap().to_string()));
            }
        }
        for (tree, spec) in specs {
            let tl = cli(dir, &["task", "list", &format!("{tree}/{spec}")]);
            for t in tl["tasks"].as_array().unwrap() {
                rows.push((
                    tree.clone(),
                    spec.clone(),
                    t["id"].as_str().unwrap().to_string(),
                    t["status"].as_str().unwrap().to_string(),
                ));
            }
        }
        rows.sort();
        rows
    }

    /// The same rows from the graph document, plus the keys it flags
    /// as conflicting (more than one live head).
    fn graph_task_rows(doc: &Value) -> (Vec<Row>, Vec<(String, String, String)>) {
        let nodes = doc["nodes"].as_array().unwrap();
        let label = |id: &Value| {
            nodes.iter().find(|n| &n["id"] == id).unwrap()["label"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let parent = |id: &Value| nodes.iter().find(|n| &n["id"] == id).unwrap()["parent"].clone();
        let (mut rows, mut conflicts) = (Vec::new(), Vec::new());
        for n in nodes
            .iter()
            .filter(|n| n["kind"] == "task" && n.get("ghost").is_none())
        {
            let (tree, spec) = (label(&parent(&n["parent"])), label(&n["parent"]));
            let id = n["task_id"].as_str().unwrap().to_string();
            if n.get("conflict").is_some() {
                conflicts.push((tree.clone(), spec.clone(), id.clone()));
            }
            rows.push((tree, spec, id, n["status"].as_str().unwrap().to_string()));
        }
        rows.sort();
        conflicts.sort();
        (rows, conflicts)
    }

    fn keys(rows: &[Row]) -> Vec<(String, String, String)> {
        let mut k: Vec<_> = rows
            .iter()
            .map(|(a, b, c, _)| (a.clone(), b.clone(), c.clone()))
            .collect();
        k.dedup();
        k
    }

    fn claim_iri_of(doc: &Value, id: &str) -> String {
        node(doc, id)["claim_iri"].as_str().unwrap().to_string()
    }

    #[test]
    fn graph_task_set_matches_task_list_across_the_estate() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let s = |args: &[&str]| {
            let mut a = vec!["--session", "s1"];
            a.extend_from_slice(args);
            cli(dir, &a);
        };
        cli(dir, &["init"]);
        cli(dir, &["session", "start", "s1"]);
        s(&["phase", "set", "plan"]);
        for t in ["web", "ops", "old"] {
            s(&["tree", "add", t, "--description", t]);
        }
        for sp in ["web/login", "web/billing", "ops/deploy", "old/legacy"] {
            s(&["spec", "add", sp, "--goal", "g"]);
        }
        let add = |sp: &str, id: &str, deps: &str| {
            let mut a = vec!["task", "add", sp, "do it", "--id", id];
            if !deps.is_empty() {
                a.extend_from_slice(&["--depends-on", deps]);
            }
            s(&a);
        };
        add("web/login", "t1", "");
        add("web/login", "t2", "t1");
        add("web/login", "t3", "t2");
        add("web/login", "t4", "");
        add("web/billing", "t1", "");
        add("web/billing", "t2", "t1");
        add("ops/deploy", "t1", "");
        add("ops/deploy", "t2", "t1");
        add("ops/deploy", "t3", "");
        add("old/legacy", "t1", "");
        s(&["phase", "set", "agree"]);
        s(&["phase", "set", "execute"]);
        s(&["task", "claim", "web/login", "t1"]);
        s(&["task", "done", "web/login", "t1"]);
        s(&["task", "claim", "web/login", "t2"]);
        s(&["phase", "set", "reflect"]);
        s(&["phase", "set", "replan"]);
        s(&[
            "task",
            "cancel",
            "web/login",
            "t4",
            "--reason",
            "not needed",
        ]);
        s(&["phase", "set", "agree"]);
        s(&["phase", "set", "execute"]);
        s(&["task", "wait", "web/billing", "t1", "--reason", "vendor"]);
        s(&[
            "task",
            "update",
            "web/billing",
            "t2",
            "--summary",
            "renamed",
        ]);
        s(&["task", "claim", "ops/deploy", "t1"]);
        s(&["task", "block", "ops/deploy", "t1"]);
        s(&["spec", "update", "web/billing", "--status", "draft"]);
        s(&["outcome", "add", "old/legacy", "--status", "abandoned"]);
        s(&["tree", "close", "old"]);

        let all = ["--include", "closed-trees"];
        let doc = graph_json(dir, &all);
        let cli_rows = cli_task_rows(dir);
        let (graph_rows, conflicts) = graph_task_rows(&doc);
        assert_eq!(cli_rows.len(), 10, "{cli_rows:?}");
        assert_eq!(graph_rows, cli_rows, "CLI-written estate: identical");
        assert!(conflicts.is_empty());

        // Hand-written claims in the forms the CLI reads literally, in a
        // second asserter's log.
        let short = |iri: String| iri.trim_start_matches("synthesist:claim/").to_string();
        let d2 = short(claim_iri_of(&doc, "task:ops/deploy/t2"));
        let d3 = short(claim_iri_of(&doc, "task:ops/deploy/t3"));
        let b1 = claim_iri_of(&doc, "task:web/billing/t1");
        let at = "2030-01-01T00:00:00.000Z";
        let raw = |id: &str, tree: &str, spec: &str, tid: &str, status: &str| {
            claim(
                id,
                "Task",
                at,
                json!({"tree": tree, "spec": spec, "id": tid,
                "summary": "raw", "status": status}),
                None,
            )
        };
        // 1. A second live head for web/login/t3 (no supersedes).
        let dup_head = raw("x1", "web", "login", "t3", "waiting");
        // 2. Supersedes spelled as a full IRI: does not supersede.
        let mut expanded = raw("x2", "ops", "deploy", "t2", "done");
        expanded["synthesist:supersedes"] =
            json!(format!("https://nomograph.org/synthesist/claim/{d2}"));
        // 3. @type spelled as a full IRI: not a task to any command.
        let mut full_type = raw("x3", "ops", "deploy", "t9", "pending");
        full_type["@type"] = json!("https://nomograph.org/synthesist/Task");
        // 4. Supersedes as a list: supersedes each member.
        let mut listed = raw("x4", "ops", "deploy", "t3", "done");
        listed["synthesist:supersedes"] = json!([format!("synthesist:claim/{d3}")]);
        // 5. The same @id as web/billing/t1's head with other content.
        let mut same_id = raw("x5", "web", "billing", "t1", "blocked");
        same_id["@id"] = json!(b1);
        // 6. A status outside the schema, kept raw by both.
        let mut odd = raw("x6", "web", "login", "t2", "x\" onfocus=\"alert(1)");
        odd["synthesist:supersedes"] = json!(format!(
            "synthesist:claim/{}",
            short(claim_iri_of(&doc, "task:web/login/t2"))
        ));
        // `zz-` sorts after the CLI's own log, so line 5 is read last.
        write_log(
            dir,
            "zz-other",
            &[dup_head, expanded, full_type, listed, same_id, odd],
        );

        let doc = graph_json(dir, &all);
        let cli_rows = cli_task_rows(dir);
        let (graph_rows, conflicts) = graph_task_rows(&doc);
        // Same keys; every graph row is a CLI row; the extra CLI rows are
        // exactly the duplicate live heads the graph flags as conflicts.
        assert_eq!(keys(&graph_rows), keys(&cli_rows));
        assert!(
            graph_rows.iter().all(|r| cli_rows.contains(r)),
            "{graph_rows:?}\n{cli_rows:?}"
        );
        let mut multi: Vec<(String, String, String)> = keys(&cli_rows)
            .into_iter()
            .filter(|k| {
                cli_rows
                    .iter()
                    .filter(|r| (&r.0, &r.1, &r.2) == (&k.0, &k.1, &k.2))
                    .count()
                    > 1
            })
            .collect();
        multi.sort();
        assert_eq!(multi, conflicts);
        let k = |a: &str, b: &str, c: &str| (a.to_string(), b.to_string(), c.to_string());
        assert_eq!(
            conflicts,
            vec![k("ops", "deploy", "t2"), k("web", "login", "t3")]
        );
        assert_eq!(cli_rows.len(), graph_rows.len() + 2);
        let row = |id: &str| node(&doc, id)["status"].as_str().unwrap().to_string();
        assert_eq!(row("task:ops/deploy/t3"), "done");
        assert_eq!(row("task:web/billing/t1"), "blocked");
        assert_eq!(row("task:web/login/t2"), "x\" onfocus=\"alert(1)");
        assert!(!node_ids(&doc).contains(&"task:ops/deploy/t9".to_string()));
        assert_eq!(doc["estate"]["expanded_iri_types"], 1);
        assert_eq!(doc["estate"]["expanded_iri_supersedes"], 1);
        assert_eq!(doc["estate"]["duplicate_claim_ids"], 1);
        assert_eq!(doc["counts"]["anomalies"]["unknown_task_statuses"], 1);
    }

    // ---------------------------------------------------------------
    // Hostile text in every field of the HTML page.
    // ---------------------------------------------------------------

    /// One payload per markup context the page uses.
    const XSS: [&str; 5] = [
        "x\" onfocus=\"document.title='XSS-STATUS'\" autofocus=\"",
        "</script><script>document.title='XSS1'</script>",
        "\"><img src=x onerror=\"document.title='XSS2'\">",
        "x' onmouseover='document.title=\"XSS3\"'",
        "toString",
    ];

    /// An estate whose every text field, id, name and status carries a
    /// payload (tests here and the browser checks use the same shape).
    fn hostile_estate(dir: &Path) {
        let mut docs = Vec::new();
        let mut n = 0;
        let mut id = || {
            n += 1;
            format!("h{n}")
        };
        for (i, p) in XSS.iter().enumerate() {
            let tree = format!("tree{i}{p}");
            let spec = format!("spec{i}{p}");
            docs.push(claim(
                &id(),
                "Tree",
                "2026-01-01T00:00:00.000Z",
                json!({"name": tree, "description": p, "status": p}),
                None,
            ));
            docs.push(claim(&id(), "Spec", "2026-01-01T00:00:00.000Z",
                json!({"tree": tree, "id": spec, "status": p, "goal": p, "constraints": p, "decisions": p}), None));
            docs.push(claim(&id(), "Task", "2026-01-01T00:00:00.000Z",
                json!({"tree": tree, "spec": spec, "id": format!("t{p}"), "summary": p, "status": p,
                       "description": p, "owner": p, "gate": p, "files": [p], "dependsOn": [format!("u{p}")],
                       "acceptance": [{"criterion": p, "verifyCmd": p}]}), None));
            docs.push(claim(&id(), "Task", "2026-01-01T00:00:00.000Z",
                json!({"tree": tree, "spec": spec, "id": format!("u{p}"), "summary": p, "status": "pending",
                       "dependsOn": [format!("missing{p}")]}), None));
            docs.push(claim(
                &id(),
                "Discovery",
                "2026-01-01T00:00:00.000Z",
                json!({"tree": tree, "spec": spec, "id": format!("d{p}"), "date": p, "finding": p,
                       "impact": p, "action": p}),
                None,
            ));
            docs.push(claim(
                &id(),
                "Outcome",
                "2026-01-01T00:00:00.000Z",
                json!({"tree": tree, "spec": spec, "status": p, "note": p, "linkedSpec": p}),
                None,
            ));
            docs.push(claim(&id(), "Campaign", "2026-01-01T00:00:00.000Z",
                json!({"tree": tree, "spec": spec, "kind": p, "title": p, "summary": p, "blockedBy": [p]}), None));
        }
        write_log(dir, "user-local-test", &docs);
    }

    #[test]
    fn html_page_keeps_hostile_values_out_of_markup() {
        let tmp = tempfile::tempdir().unwrap();
        hostile_estate(tmp.path());
        let doc = graph_json(tmp.path(), &["--include", "discoveries"]);
        let a = &doc["counts"]["anomalies"];
        assert_eq!(a["unknown_task_statuses"], XSS.len(), "{a}");
        assert_eq!(a["unknown_spec_statuses"], XSS.len(), "{a}");
        assert_eq!(a["unknown_outcome_statuses"], XSS.len(), "{a}");

        let out = graph_cmd(
            tmp.path(),
            &["--format", "html", "--include", "discoveries"],
        )
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
        let html = String::from_utf8(out).unwrap();
        // Outside the JSON data block (which is \u-escaped and parsed
        // with JSON.parse), no payload may appear as markup.
        let open = "<script id=\"graph-data\" type=\"application/json\">";
        let start = html.find(open).unwrap() + open.len();
        let end = start + html[start..].find("</script>").unwrap();
        let data = &html[start..end];
        let rest = format!("{}{}", &html[..start], &html[end..]);
        assert!(!data.contains('<') && !data.contains('>'));
        let lower = rest.to_ascii_lowercase();
        for bad in [
            "onfocus=\"",
            "onerror=\"",
            "onmouseover='",
            "autofocus=\"",
            "<img",
            "document.title='xss",
        ] {
            assert!(!lower.contains(bad), "{bad} in markup");
        }
        assert_eq!(html.matches("<script").count(), 2);
        assert_eq!(html.matches("</script").count(), 2);
        let csp = html
            .split("Content-Security-Policy\" content=\"")
            .nth(1)
            .unwrap();
        let csp = &csp[..csp.find('"').unwrap()];
        assert!(
            csp.contains("script-src 'sha256-") && !csp.contains("unsafe-inline"),
            "{csp}"
        );
        // The document still carries the raw values (they are data).
        let v: Value = serde_json::from_str(data).unwrap();
        assert!(
            v["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["status"] == XSS[0])
        );
    }

    /// The pure helpers of graph.js (closed class tables, hash encoding,
    /// search highlighting) under node, when node is installed.
    #[test]
    fn graph_js_pure_helpers() {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/graph_js/pure_helpers.test.js");
        match std::process::Command::new("node").arg(&script).output() {
            Ok(out) => assert!(
                out.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
            Err(e) => eprintln!("skipping graph_js_pure_helpers: node not runnable ({e})"),
        }
    }
}
