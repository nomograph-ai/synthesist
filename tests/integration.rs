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

/// Run a command as session `s1` and parse its JSON stdout. Panics with
/// the command and stderr when it fails.
fn ok_json(dir: &TempDir, args: &[&str]) -> serde_json::Value {
    let out = synth(dir)
        .args(["--session", "s1"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{args:?} printed non-JSON ({e})"))
}

/// Run a command as session `s1`, expect failure, and return stderr.
fn err_text(dir: &TempDir, args: &[&str]) -> String {
    let out = synth(dir)
        .args(["--session", "s1"])
        .args(args)
        .output()
        .unwrap();
    assert!(!out.status.success(), "{args:?} should have failed");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A fresh estate with session `s1` in PLAN, tree `k` and spec `k/s`.
fn estate_in_plan() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    ok_json(&tmp, &["phase", "set", "plan"]);
    ok_json(&tmp, &["tree", "add", "k", "--description", "d"]);
    ok_json(&tmp, &["spec", "add", "k/s", "--goal", "g"]);
    tmp
}

/// Walk session `s1` from PLAN through AGREE into EXECUTE.
fn plan_to_execute(dir: &TempDir) {
    ok_json(dir, &["phase", "set", "agree"]);
    ok_json(dir, &["phase", "set", "execute"]);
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
// Stored properties survive later writes (enforcement t3)
// -----------------------------------------------------------------------------

/// Every task write supersedes the live head with a copy of it, so a
/// property the read path drops is gone for good. Walk two tasks through
/// every writing command and check nothing set earlier is lost.
#[test]
fn test_task_properties_survive_later_writes() {
    let tmp = estate_in_plan();
    let criteria = serde_json::json!([
        {"criterion": "builds", "verify_cmd": "true"},
        {"criterion": "tests pass", "verify_cmd": "exit 0"},
    ]);
    for id in ["t1", "t2"] {
        ok_json(
            &tmp,
            &[
                "task",
                "add",
                "k/s",
                "work",
                "--id",
                id,
                "--gate",
                "human",
                "--files",
                "a.rs,b.rs",
                "--description",
                "long form",
            ],
        );
        ok_json(
            &tmp,
            &[
                "task",
                "acceptance",
                "k/s",
                id,
                "--criterion",
                "builds",
                "--verify",
                "true",
            ],
        );
        let t = ok_json(
            &tmp,
            &[
                "task",
                "acceptance",
                "k/s",
                id,
                "--criterion",
                "tests pass",
                "--verify",
                "exit 0",
            ],
        );
        assert_eq!(
            t["acceptance"], criteria,
            "second criterion replaced the first"
        );
    }
    plan_to_execute(&tmp);

    // t1: claim, update, reset, claim again, done.
    let t = ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    assert_eq!(t["owner"], "s1");
    let t = ok_json(
        &tmp,
        &["task", "update", "k/s", "t1", "--summary", "reworded"],
    );
    assert_eq!(t["owner"], "s1", "update dropped owner");
    assert_eq!(t["status"], "in_progress");
    ok_json(&tmp, &["task", "reset", "k/s", "t1", "--reason", "crashed"]);
    let t = ok_json(&tmp, &["task", "show", "k/s", "t1"]);
    assert_eq!(t["status"], "pending");
    assert!(t.get("owner").is_none(), "reset must clear owner: {t}");
    assert_eq!(t["reset_reason"], "crashed");
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    ok_json(&tmp, &["task", "done", "k/s", "t1"]);
    let t = ok_json(&tmp, &["task", "show", "k/s", "t1"]);
    assert_eq!(t["status"], "done");
    assert_eq!(t["summary"], "reworded");
    assert_eq!(t["owner"], "s1");
    assert_eq!(t["reset_reason"], "crashed");
    assert_eq!(t["gate"], "human");
    assert_eq!(t["description"], "long form");
    assert_eq!(t["files"], serde_json::json!(["a.rs", "b.rs"]));
    assert_eq!(
        t["acceptance"], criteria,
        "acceptance lost on the way to done"
    );

    // t2: claim, wait, block, cancel.
    ok_json(&tmp, &["task", "claim", "k/s", "t2"]);
    ok_json(&tmp, &["task", "wait", "k/s", "t2", "--reason", "MR !1"]);
    let t = ok_json(&tmp, &["task", "block", "k/s", "t2"]);
    assert_eq!(t["wait_reason"], "MR !1", "block dropped wait_reason");
    ok_json(
        &tmp,
        &[
            "--force", "task", "cancel", "k/s", "t2", "--reason", "dropped",
        ],
    );
    let t = ok_json(&tmp, &["task", "show", "k/s", "t2"]);
    assert_eq!(t["status"], "cancelled");
    assert_eq!(t["failure_note"], "dropped");
    assert_eq!(t["wait_reason"], "MR !1");
    assert_eq!(t["owner"], "s1");
    assert_eq!(t["acceptance"], criteria);

    // `task list` carries the same detail as `task show`.
    let listed = ok_json(&tmp, &["task", "list", "k/s"]);
    assert_eq!(listed["tasks"][1], t);
}

/// `spec update` must not drop the pinned agree snapshot when it
/// changes an unrelated field.
#[test]
fn test_spec_update_keeps_agree_snapshot() {
    let tmp = estate_in_plan();
    let pinned = serde_json::json!(["synthesist:claim/aaa", "synthesist:claim/bbb"]);
    ok_json(
        &tmp,
        &[
            "spec",
            "update",
            "k/s",
            "--agree-snapshot",
            "synthesist:claim/aaa,synthesist:claim/bbb",
        ],
    );
    assert_eq!(
        ok_json(&tmp, &["spec", "show", "k/s"])["agree_snapshot"],
        pinned
    );
    ok_json(&tmp, &["spec", "update", "k/s", "--goal", "new goal"]);
    ok_json(&tmp, &["spec", "update", "k/s", "--constraints", "none"]);
    let spec = ok_json(&tmp, &["spec", "show", "k/s"]);
    assert_eq!(spec["goal"], "new goal");
    assert_eq!(spec["agree_snapshot"], pinned, "snapshot lost on update");
}

// -----------------------------------------------------------------------------
// Writes need an existing, open parent (enforcement t8)
// -----------------------------------------------------------------------------

/// Every `add` command refuses a tree or spec that was never created,
/// names what is missing, and writes nothing.
#[test]
fn test_add_commands_reject_missing_parents() {
    let tmp = estate_in_plan();
    let no_tree = "tree ghost does not exist";
    let no_spec = "spec k/ghost does not exist";
    let cases: [(&[&str], &str); 9] = [
        (&["spec", "add", "ghost/s", "--goal", "g"], no_tree),
        (&["task", "add", "ghost/s", "work"], no_tree),
        (&["task", "add", "k/ghost", "work"], no_spec),
        (&["discovery", "add", "ghost/s", "--finding", "f"], no_tree),
        (&["discovery", "add", "k/ghost", "--finding", "f"], no_spec),
        (
            &["outcome", "add", "k/ghost", "--status", "completed"],
            no_spec,
        ),
        (
            &["campaign", "add", "ghost", "s", "--summary", "x"],
            no_tree,
        ),
        (
            &["campaign", "add", "k", "ghost", "--summary", "x"],
            no_spec,
        ),
        (
            &[
                "campaign",
                "add",
                "ghost",
                "later",
                "--backlog",
                "--title",
                "x",
            ],
            no_tree,
        ),
    ];
    for (args, expected) in cases {
        let err = err_text(&tmp, args);
        assert!(err.contains(expected), "{args:?}: {err}");
        assert!(err.contains("synthesist "), "{args:?} names no fix: {err}");
    }
    assert_eq!(
        ok_json(&tmp, &["task", "list", "k/ghost"])["tasks"],
        serde_json::json!([])
    );
    assert_eq!(
        ok_json(&tmp, &["spec", "list", "ghost"])["specs"],
        serde_json::json!([])
    );
    assert_eq!(
        ok_json(&tmp, &["discovery", "list", "k/ghost"])["discoveries"],
        serde_json::json!([])
    );
    assert_eq!(
        ok_json(&tmp, &["campaign", "list", "ghost"])["campaigns"],
        serde_json::json!([])
    );
}

/// The same commands succeed under an existing tree and spec, and a
/// backlog campaign entry may name a spec that does not exist yet.
#[test]
fn test_add_commands_accept_existing_parents() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "work"]);
    ok_json(&tmp, &["discovery", "add", "k/s", "--finding", "f"]);
    ok_json(&tmp, &["outcome", "add", "k/s", "--status", "completed"]);
    ok_json(&tmp, &["campaign", "add", "k", "s", "--summary", "x"]);
    ok_json(
        &tmp,
        &["campaign", "add", "k", "later", "--backlog", "--title", "x"],
    );
}

/// A closed tree accepts no new specs, tasks or discoveries, and the
/// error says the tree is closed rather than missing. Reads still work.
#[test]
fn test_add_commands_reject_closed_tree() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "before close"]);
    ok_json(&tmp, &["tree", "close", "k"]);
    let cases: [&[&str]; 5] = [
        &["spec", "add", "k/s2", "--goal", "g"],
        &["task", "add", "k/s", "after close"],
        &["discovery", "add", "k/s", "--finding", "f"],
        &["outcome", "add", "k/s", "--status", "completed"],
        &["campaign", "add", "k", "s", "--summary", "x"],
    ];
    for args in cases {
        let err = err_text(&tmp, args);
        assert!(err.contains("tree k is closed"), "{args:?}: {err}");
    }
    let tasks = ok_json(&tmp, &["task", "list", "k/s"]);
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);
}

// -----------------------------------------------------------------------------
// task list --active / --human (enforcement t8)
// -----------------------------------------------------------------------------

#[test]
fn test_task_list_active_hides_cancelled() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "keep"]);
    ok_json(&tmp, &["task", "add", "k/s", "drop"]);
    ok_json(&tmp, &["task", "cancel", "k/s", "t2", "--reason", "no"]);
    let ids = |v: &serde_json::Value| -> Vec<String> {
        v["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(ids(&ok_json(&tmp, &["task", "list", "k/s"])), ["t1", "t2"]);
    assert_eq!(
        ids(&ok_json(&tmp, &["task", "list", "k/s", "--active"])),
        ["t1"]
    );
}

#[test]
fn test_task_list_human_prints_a_table() {
    let tmp = estate_in_plan();
    ok_json(
        &tmp,
        &["task", "add", "k/s", "first thing", "--gate", "human"],
    );
    ok_json(
        &tmp,
        &["task", "add", "k/s", "second", "--depends-on", "t1"],
    );
    ok_json(&tmp, &["task", "cancel", "k/s", "t2"]);
    let table = |extra: &[&str]| -> String {
        let out = synth(&tmp)
            .args(["task", "list", "k/s", "--human"])
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let all = table(&[]);
    let lines: Vec<&str> = all.lines().collect();
    assert_eq!(lines.len(), 3, "{all}");
    assert!(lines[0].starts_with("ID"), "{all}");
    assert!(lines[0].contains("STATUS") && lines[0].contains("SUMMARY"));
    assert!(lines[1].contains("pending") && lines[1].contains("human"));
    assert!(lines[1].ends_with("first thing"));
    assert!(lines[2].contains("cancelled") && lines[2].contains("t1"));
    assert!(serde_json::from_str::<serde_json::Value>(&all).is_err());
    assert_eq!(table(&["--active"]).lines().count(), 2);
}
