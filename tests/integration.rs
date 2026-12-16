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
    let t = ok_json(
        &tmp,
        &["task", "claim", "k/s", "t1", "--approved-by", "josh"],
    );
    assert_eq!(t["owner"], "s1");
    let t = ok_json(
        &tmp,
        &[
            "--force",
            "task",
            "update",
            "k/s",
            "t1",
            "--summary",
            "reworded",
        ],
    );
    assert_eq!(t["owner"], "s1", "update dropped owner");
    assert_eq!(t["status"], "in_progress");
    ok_json(&tmp, &["task", "reset", "k/s", "t1", "--reason", "crashed"]);
    let t = ok_json(&tmp, &["task", "show", "k/s", "t1"]);
    assert_eq!(t["status"], "pending");
    assert!(t.get("owner").is_none(), "reset must clear owner: {t}");
    assert_eq!(t["reset_reason"], "crashed");
    ok_json(
        &tmp,
        &["task", "claim", "k/s", "t1", "--approved-by", "josh"],
    );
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
    ok_json(
        &tmp,
        &["task", "claim", "k/s", "t2", "--approved-by", "josh"],
    );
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

// -----------------------------------------------------------------------------
// Task status transitions (enforcement t5)
// -----------------------------------------------------------------------------

/// A fresh estate holding task `k/s/t1` in `status`. Setup and the
/// command under test run with `--force`, which lifts the phase gates
/// but never the transition table.
fn estate_with_task_in(status: &str) -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    ok_json(&tmp, &["--force", "tree", "add", "k", "--description", "d"]);
    ok_json(&tmp, &["--force", "spec", "add", "k/s", "--goal", "g"]);
    ok_json(&tmp, &["--force", "task", "add", "k/s", "work"]);
    let steps: &[&[&str]] = match status {
        "pending" => &[],
        "in_progress" => &[&["claim"]],
        "done" => &[&["claim"], &["done"]],
        "blocked" => &[&["block"]],
        "waiting" => &[&["wait", "--reason", "r"]],
        "cancelled" => &[&["cancel"]],
        other => panic!("unknown status {other}"),
    };
    for step in steps {
        let mut args = vec!["--force", "task", step[0], "k/s", "t1"];
        args.extend_from_slice(&step[1..]);
        ok_json(&tmp, &args);
    }
    assert_eq!(
        ok_json(&tmp, &["task", "show", "k/s", "t1"])["status"],
        status
    );
    tmp
}

/// Run `task <command>` on a task in `from`. `to` is the status the
/// command must leave it in, or `None` when the command must be
/// refused, name the task, its status and the accepted statuses, and
/// leave the task untouched.
fn check_cell(command: &str, from: &str, to: Option<&str>) {
    let tmp = estate_with_task_in(from);
    let mut args = vec!["--force", "task", command, "k/s", "t1"];
    args.extend_from_slice(match command {
        "wait" => &["--reason", "again"],
        "update" => &["--summary", "reworded"],
        "acceptance" => &["--criterion", "c", "--verify", "true"],
        _ => &[],
    });
    match to {
        Some(expected) => {
            ok_json(&tmp, &args);
            assert_eq!(
                ok_json(&tmp, &["task", "show", "k/s", "t1"])["status"],
                expected
            );
        }
        None => {
            let before = ok_json(&tmp, &["task", "show", "k/s", "t1"]);
            let err = err_text(&tmp, &args);
            let prefix = format!("task k/s/t1 is {from}; `task {command}` is accepted only from: ");
            assert!(err.contains(&prefix), "{err}");
            assert!(!err.contains(&format!("from: {from}")), "{err}");
            assert_eq!(ok_json(&tmp, &["task", "show", "k/s", "t1"]), before);
        }
    }
}

/// One test per cell of the command-by-status matrix.
macro_rules! transition_cells {
    ($($name:ident: $command:literal from $from:literal => $to:expr;)*) => {
        $(
            #[test]
            fn $name() {
                check_cell($command, $from, $to);
            }
        )*
    };
}

transition_cells! {
    claim_from_pending: "claim" from "pending" => Some("in_progress");
    claim_from_in_progress: "claim" from "in_progress" => None;
    claim_from_done: "claim" from "done" => None;
    claim_from_blocked: "claim" from "blocked" => None;
    claim_from_waiting: "claim" from "waiting" => None;
    claim_from_cancelled: "claim" from "cancelled" => None;

    done_from_pending: "done" from "pending" => None;
    done_from_in_progress: "done" from "in_progress" => Some("done");
    done_from_done: "done" from "done" => None;
    done_from_blocked: "done" from "blocked" => None;
    done_from_waiting: "done" from "waiting" => None;
    done_from_cancelled: "done" from "cancelled" => None;

    reset_from_pending: "reset" from "pending" => None;
    reset_from_in_progress: "reset" from "in_progress" => Some("pending");
    reset_from_done: "reset" from "done" => None;
    reset_from_blocked: "reset" from "blocked" => Some("pending");
    reset_from_waiting: "reset" from "waiting" => Some("pending");
    reset_from_cancelled: "reset" from "cancelled" => None;

    block_from_pending: "block" from "pending" => Some("blocked");
    block_from_in_progress: "block" from "in_progress" => Some("blocked");
    block_from_done: "block" from "done" => None;
    block_from_blocked: "block" from "blocked" => None;
    block_from_waiting: "block" from "waiting" => Some("blocked");
    block_from_cancelled: "block" from "cancelled" => None;

    wait_from_pending: "wait" from "pending" => Some("waiting");
    wait_from_in_progress: "wait" from "in_progress" => Some("waiting");
    wait_from_done: "wait" from "done" => None;
    wait_from_blocked: "wait" from "blocked" => Some("waiting");
    wait_from_waiting: "wait" from "waiting" => None;
    wait_from_cancelled: "wait" from "cancelled" => None;

    cancel_from_pending: "cancel" from "pending" => Some("cancelled");
    cancel_from_in_progress: "cancel" from "in_progress" => Some("cancelled");
    cancel_from_done: "cancel" from "done" => None;
    cancel_from_blocked: "cancel" from "blocked" => Some("cancelled");
    cancel_from_waiting: "cancel" from "waiting" => Some("cancelled");
    cancel_from_cancelled: "cancel" from "cancelled" => None;

    update_from_pending: "update" from "pending" => Some("pending");
    update_from_in_progress: "update" from "in_progress" => Some("in_progress");
    update_from_done: "update" from "done" => None;
    update_from_blocked: "update" from "blocked" => Some("blocked");
    update_from_waiting: "update" from "waiting" => Some("waiting");
    update_from_cancelled: "update" from "cancelled" => None;

    acceptance_from_pending: "acceptance" from "pending" => Some("pending");
    acceptance_from_in_progress: "acceptance" from "in_progress" => Some("in_progress");
    acceptance_from_done: "acceptance" from "done" => None;
    acceptance_from_blocked: "acceptance" from "blocked" => Some("blocked");
    acceptance_from_waiting: "acceptance" from "waiting" => Some("waiting");
    acceptance_from_cancelled: "acceptance" from "cancelled" => None;
}

/// `task reset <tree/spec> <id>` resets that task and no other, and a
/// bare `task reset` (no task named) still resets everything the
/// session owns that is in progress.
#[test]
fn test_reset_single_task_and_bulk_by_session() {
    let tmp = estate_with_task_in("in_progress");
    ok_json(&tmp, &["--force", "task", "add", "k/s", "second"]);
    ok_json(&tmp, &["--force", "task", "claim", "k/s", "t2"]);
    ok_json(&tmp, &["--force", "task", "add", "k/s", "third"]);
    ok_json(&tmp, &["--force", "task", "claim", "k/s", "t3"]);

    let one = ok_json(&tmp, &["--force", "task", "reset", "k/s", "t1"]);
    assert_eq!(one["id"], "t1");
    assert_eq!(one["status"], "pending");
    assert_eq!(
        ok_json(&tmp, &["task", "show", "k/s", "t2"])["status"],
        "in_progress"
    );

    let bulk = ok_json(&tmp, &["--force", "task", "reset", "--reason", "crash"]);
    let ids: Vec<&str> = bulk["reset"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["t2", "t3"]);
    for id in ["t2", "t3"] {
        let t = ok_json(&tmp, &["task", "show", "k/s", id]);
        assert_eq!(t["status"], "pending");
        assert!(t.get("owner").is_none());
    }
}

// -----------------------------------------------------------------------------
// Claim preconditions and ownership (enforcement t6)
// -----------------------------------------------------------------------------

/// Run a command as `session` with `--force` (lifting the phase gates
/// only) and return `(succeeded, stdout, stderr)`.
fn forced_as(dir: &TempDir, session: &str, args: &[&str]) -> (bool, String, String) {
    let out = synth(dir)
        .args(["--session", session, "--force"])
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn show(dir: &TempDir, id: &str) -> serde_json::Value {
    ok_json(dir, &["task", "show", "k/s", id])
}

#[test]
fn test_claim_rejects_unmet_dependencies() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "first"]);
    ok_json(&tmp, &["task", "add", "k/s", "second"]);
    ok_json(
        &tmp,
        &["task", "add", "k/s", "third", "--depends-on", "t1,t2"],
    );
    plan_to_execute(&tmp);

    let err = err_text(&tmp, &["task", "claim", "k/s", "t3"]);
    assert!(
        err.contains(
            "task k/s/t3 cannot be claimed: dependency t1 is pending, not done; \
             dependency t2 is pending, not done."
        ),
        "{err}"
    );
    // --force lifts phase gates, not dependencies.
    let err = err_text(&tmp, &["--force", "task", "claim", "k/s", "t3"]);
    assert!(err.contains("dependency t1 is pending, not done"), "{err}");
    assert_eq!(show(&tmp, "t3")["status"], "pending");

    // One dependency done: only the other is named.
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    let err = err_text(&tmp, &["task", "claim", "k/s", "t3"]);
    assert!(
        err.contains("dependency t1 is in_progress, not done"),
        "{err}"
    );
    ok_json(&tmp, &["task", "done", "k/s", "t1"]);
    let err = err_text(&tmp, &["task", "claim", "k/s", "t3"]);
    assert!(!err.contains("dependency t1"), "{err}");
    assert!(err.contains("dependency t2 is pending, not done"), "{err}");

    // Both done: the claim goes through.
    ok_json(&tmp, &["task", "claim", "k/s", "t2"]);
    ok_json(&tmp, &["task", "done", "k/s", "t2"]);
    assert_eq!(
        ok_json(&tmp, &["task", "claim", "k/s", "t3"])["status"],
        "in_progress"
    );
}

#[test]
fn test_claim_treats_cancelled_dependency_as_unmet() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "first"]);
    ok_json(
        &tmp,
        &["task", "add", "k/s", "second", "--depends-on", "t1"],
    );
    ok_json(&tmp, &["task", "cancel", "k/s", "t1"]);
    plan_to_execute(&tmp);
    let err = err_text(&tmp, &["task", "claim", "k/s", "t2"]);
    assert!(
        err.contains("dependency t1 is cancelled, not done"),
        "{err}"
    );
    assert!(err.contains("task update"), "names no way out: {err}");
}

#[test]
fn test_claim_human_gate_needs_recorded_approval() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "gated", "--gate", "human"]);
    ok_json(&tmp, &["task", "add", "k/s", "open"]);
    plan_to_execute(&tmp);

    for args in [
        &["task", "claim", "k/s", "t1"][..],
        &["--force", "task", "claim", "k/s", "t1"][..],
        &["task", "claim", "k/s", "t1", "--approved-by", " "][..],
    ] {
        let err = err_text(&tmp, args);
        assert!(
            err.contains(
                "task k/s/t1 has gate=human; `task claim` is accepted only with --approved-by"
            ),
            "{args:?}: {err}"
        );
    }
    assert_eq!(show(&tmp, "t1")["status"], "pending");

    let claimed = ok_json(
        &tmp,
        &["task", "claim", "k/s", "t1", "--approved-by", "josh"],
    );
    assert_eq!(claimed["status"], "in_progress");
    assert_eq!(claimed["gate_approved_by"], "josh");
    // The approval stays on the task through completion.
    ok_json(&tmp, &["task", "done", "k/s", "t1"]);
    assert_eq!(show(&tmp, "t1")["gate_approved_by"], "josh");

    // An ungated task needs no approval and records none.
    let open = ok_json(
        &tmp,
        &["task", "claim", "k/s", "t2", "--approved-by", "josh"],
    );
    assert!(open.get("gate_approved_by").is_none(), "{open}");
}

/// With `--force`, another session takes the task over: the command
/// succeeds and the task now belongs to the acting session.
#[test]
fn test_force_takes_over_other_sessions_task() {
    let cases: [&[&str]; 7] = [
        &["done"],
        &["block"],
        &["wait", "--reason", "r"],
        &["cancel"],
        &["update", "--summary", "mine now"],
        &["acceptance", "--criterion", "c", "--verify", "true"],
        &["reset"],
    ];
    for case in cases {
        let tmp = estate_with_task_in("in_progress");
        synth(&tmp)
            .args(["session", "start", "s2"])
            .assert()
            .success();
        assert_eq!(show(&tmp, "t1")["owner"], "s1");

        let mut args = vec!["task", case[0], "k/s", "t1"];
        args.extend_from_slice(&case[1..]);
        let (ok, _, err) = forced_as(&tmp, "s2", &args);
        assert!(ok, "forced takeover with {case:?} failed: {err}");
        let after = show(&tmp, "t1");
        if case[0] == "reset" {
            assert!(after.get("owner").is_none(), "{after}");
        } else {
            assert_eq!(after["owner"], "s2", "takeover must reassign: {after}");
        }
    }
}

/// Without `--force`, every writing command on a task another session
/// owns is refused, names the owner, and leaves the task untouched.
#[test]
fn test_other_sessions_task_needs_force() {
    let cases: [&[&str]; 7] = [
        &["done"],
        &["block"],
        &["wait", "--reason", "r"],
        &["cancel"],
        &["update", "--summary", "mine now"],
        &["acceptance", "--criterion", "c", "--verify", "true"],
        &["reset"],
    ];
    // One estate: s1 owns t1 and is in EXECUTE; s2 walks to the phase
    // each command is allowed in, so only ownership can refuse it.
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "work"]);
    plan_to_execute(&tmp);
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    synth(&tmp)
        .args(["session", "start", "s2"])
        .assert()
        .success();
    let before = show(&tmp, "t1");

    for case in cases {
        let mut args = vec!["--session", "s2", "task", case[0], "k/s", "t1"];
        args.extend_from_slice(&case[1..]);
        let phases: &[&str] = match case[0] {
            "update" | "acceptance" | "cancel" => &["plan"],
            _ => &["plan", "agree", "execute"],
        };
        let scratch = tempfile::tempdir().unwrap();
        copy_dir(tmp.path(), scratch.path());
        for phase in phases {
            synth(&scratch)
                .args(["--session", "s2", "phase", "set", phase])
                .assert()
                .success();
        }
        let out = synth(&scratch).args(&args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{case:?} on s1's task succeeded");
        assert!(
            err.contains(&format!(
                "task k/s/t1 already owned by s1; `task {}` is accepted only from the owning session",
                case[0]
            )),
            "{case:?}: {err}"
        );
        assert!(err.contains("--force"), "{err}");
        let after: serde_json::Value = serde_json::from_slice(
            &synth(&scratch)
                .args(["task", "show", "k/s", "t1"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(after, before, "{case:?} changed the task");
    }
}

/// The owner's own commands, and commands on a task nobody owns, are
/// not affected by the ownership rule.
#[test]
fn test_owner_and_unowned_tasks_are_unaffected() {
    let tmp = estate_with_task_in("in_progress");
    synth(&tmp)
        .args(["session", "start", "s2"])
        .assert()
        .success();
    ok_json(&tmp, &["--force", "task", "block", "k/s", "t1"]);
    ok_json(&tmp, &["--force", "task", "reset", "k/s", "t1"]);
    assert!(show(&tmp, "t1").get("owner").is_none());
    // Unowned after reset: another session may claim it.
    let (ok, out, err) = forced_as(&tmp, "s2", &["task", "claim", "k/s", "t1"]);
    assert!(ok, "{err}");
    assert!(out.contains("\"owner\":\"s2\""), "{out}");
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_dir(&entry.path(), &target);
        } else if entry.file_name() != "_view.gamma" {
            std::fs::copy(entry.path(), &target).unwrap();
        }
    }
}

// -----------------------------------------------------------------------------
// Acceptance criteria run on task done (enforcement t4)
// -----------------------------------------------------------------------------

/// A fresh estate with `k/s/t1` in progress and the given
/// `(criterion, verify command)` pairs attached.
fn estate_with_criteria(criteria: &[(&str, &str)]) -> TempDir {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "work"]);
    for (criterion, verify) in criteria {
        ok_json(
            &tmp,
            &[
                "task",
                "acceptance",
                "k/s",
                "t1",
                "--criterion",
                criterion,
                "--verify",
                verify,
            ],
        );
    }
    plan_to_execute(&tmp);
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    tmp
}

#[test]
fn test_done_runs_passing_criteria_and_completes() {
    let tmp = estate_with_criteria(&[("builds", "true"), ("marker written", "touch ran.marker")]);
    let done = ok_json(&tmp, &["task", "done", "k/s", "t1"]);
    assert_eq!(done["status"], "done");
    assert_eq!(
        done["verification"],
        serde_json::json!([
            {"criterion": "builds", "verify_cmd": "true", "result": "passed"},
            {"criterion": "marker written", "verify_cmd": "touch ran.marker", "result": "passed"},
        ])
    );
    // The command really ran, in the directory the CLI was invoked from.
    assert!(tmp.path().join("ran.marker").exists());
    let stored = ok_json(&tmp, &["task", "show", "k/s", "t1"]);
    assert_eq!(stored["status"], "done");
    assert!(stored.get("verify_skipped").is_none(), "{stored}");
    assert!(stored.get("verification").is_none(), "{stored}");
}

#[test]
fn test_done_refuses_when_a_criterion_fails() {
    let tmp = estate_with_criteria(&[
        ("first fails", "echo boom-one >&2; exit 7"),
        ("passes", "true"),
        ("last fails", "echo boom-two; false"),
    ]);
    let err = err_text(&tmp, &["task", "done", "k/s", "t1"]);
    assert!(
        err.contains("task k/s/t1 stays in_progress: 2 of 3 acceptance criteria failed."),
        "{err}"
    );
    // Every failure is reported, with its criterion, command, exit
    // status and captured output; the passing one is not listed.
    assert!(
        err.contains("[1] first fails: `echo boom-one >&2; exit 7` exited with status 7"),
        "{err}"
    );
    assert!(err.contains("| boom-one"), "{err}");
    assert!(
        err.contains("[3] last fails: `echo boom-two; false` exited with status 1"),
        "{err}"
    );
    assert!(err.contains("| boom-two"), "{err}");
    assert!(!err.contains("[2]"), "{err}");
    assert!(err.contains("--skip-verify"), "{err}");
    assert_eq!(
        ok_json(&tmp, &["task", "show", "k/s", "t1"])["status"],
        "in_progress"
    );
    // --force lifts phase gates, not acceptance.
    let err = err_text(&tmp, &["--force", "task", "done", "k/s", "t1"]);
    assert!(err.contains("acceptance criteria failed"), "{err}");
}

#[test]
fn test_done_skip_verify_completes_and_is_recorded() {
    let tmp = estate_with_criteria(&[("never passes", "touch should-not-run; false")]);
    let done = ok_json(&tmp, &["task", "done", "k/s", "t1", "--skip-verify"]);
    assert_eq!(done["status"], "done");
    assert_eq!(done["verify_skipped"], true);
    assert!(!tmp.path().join("should-not-run").exists());
    let stored = ok_json(&tmp, &["task", "show", "k/s", "t1"]);
    assert_eq!(stored["verify_skipped"], true, "skip not visible: {stored}");
    let listed = ok_json(&tmp, &["task", "list", "k/s"]);
    assert_eq!(listed["tasks"][0]["verify_skipped"], true);
}

/// With no criteria there is nothing to skip, so nothing is recorded.
#[test]
fn test_done_without_criteria_records_no_skip() {
    let tmp = estate_with_criteria(&[]);
    let done = ok_json(&tmp, &["task", "done", "k/s", "t1", "--skip-verify"]);
    assert_eq!(done["status"], "done");
    assert!(done.get("verify_skipped").is_none(), "{done}");
}

#[test]
fn test_done_verify_timeout() {
    let tmp = estate_with_criteria(&[("slow", "echo began; sleep 30")]);
    let started = std::time::Instant::now();
    let err = err_text(
        &tmp,
        &["task", "done", "k/s", "t1", "--verify-timeout", "1"],
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(15));
    assert!(
        err.contains("[1] slow: `echo began; sleep 30` timed out after 1s"),
        "{err}"
    );
    assert!(err.contains("| began"), "{err}");
    assert!(err.contains("--verify-timeout"), "{err}");
    assert_eq!(
        ok_json(&tmp, &["task", "show", "k/s", "t1"])["status"],
        "in_progress"
    );
    let err = err_text(
        &tmp,
        &["task", "done", "k/s", "t1", "--verify-timeout", "0"],
    );
    assert!(err.contains("--verify-timeout"), "{err}");
}

/// Verify commands run where the CLI was invoked, not where the estate
/// lives: with `--data-dir` pointing elsewhere, a relative path in the
/// command resolves against the caller's directory.
#[test]
fn test_done_runs_in_callers_directory_not_estate() {
    let estate = estate_with_criteria(&[("marker present", "test -f here.marker")]);
    let work = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join("here.marker"), "").unwrap();
    let out = synth(&work)
        .args(["--session", "s1", "--data-dir"])
        .arg(estate.path())
        .args(["task", "done", "k/s", "t1"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// -----------------------------------------------------------------------------
// Phase transitions and per-phase writes (enforcement t7)
// -----------------------------------------------------------------------------

const PHASES: [&str; 7] = [
    "orient", "plan", "agree", "execute", "reflect", "replan", "report",
];

/// The phases `from` may move to without `--force`.
fn valid_targets(from: &str) -> &'static [&'static str] {
    match from {
        "orient" => &["plan"],
        "plan" => &["agree"],
        "agree" => &["execute"],
        "execute" => &["reflect", "report"],
        "reflect" => &["execute", "replan", "report"],
        "replan" => &["agree"],
        "report" => &[],
        other => panic!("unknown phase {other}"),
    }
}

/// A fresh estate whose session `s1` has never set a phase.
fn estate_with_fresh_session() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    tmp
}

fn phase_of(dir: &TempDir) -> String {
    ok_json(dir, &["phase", "show"])["phase"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Walk `s1` along `path` without `--force`. At every stop, first check
/// that each target outside the graph is refused and changes nothing.
fn walk_checking_every_refusal(dir: &TempDir, path: &[&str]) {
    for pair in path.windows(2) {
        let (here, next) = (pair[0], pair[1]);
        assert_eq!(phase_of(dir), here);
        for target in PHASES {
            if valid_targets(here).contains(&target) {
                continue;
            }
            let err = err_text(dir, &["phase", "set", target]);
            assert!(
                err.contains(&format!(
                    "invalid phase transition: {here} -> {target} (valid: "
                )),
                "{here} -> {target}: {err}"
            );
            assert_eq!(phase_of(dir), here, "refused transition changed the phase");
        }
        ok_json(dir, &["phase", "set", next]);
    }
}

/// A session with no Phase claim is in ORIENT: its first transition
/// must be orient -> plan, and it cannot reach EXECUTE directly.
#[test]
fn test_fresh_session_must_start_with_plan() {
    let tmp = estate_with_fresh_session();
    assert_eq!(phase_of(&tmp), "orient");
    for target in ["orient", "agree", "execute", "reflect", "replan", "report"] {
        let err = err_text(&tmp, &["phase", "set", target]);
        assert!(
            err.contains(&format!(
                "invalid phase transition: orient -> {target} (valid: plan)"
            )),
            "{target}: {err}"
        );
    }
    assert_eq!(phase_of(&tmp), "orient");
    ok_json(&tmp, &["phase", "set", "plan"]);
    assert_eq!(phase_of(&tmp), "plan");
}

/// Every edge of the transition graph, walked from a fresh session,
/// with every non-edge checked at every stop. The three paths together
/// cover all nine edges.
#[test]
fn test_every_transition_edge_from_a_fresh_session() {
    let paths: [&[&str]; 3] = [
        &[
            "orient", "plan", "agree", "execute", "reflect", "execute", "report",
        ],
        &[
            "orient", "plan", "agree", "execute", "reflect", "replan", "agree", "execute",
        ],
        &["orient", "plan", "agree", "execute", "reflect", "report"],
    ];
    for path in paths {
        let tmp = estate_with_fresh_session();
        walk_checking_every_refusal(&tmp, path);
        assert_eq!(phase_of(&tmp), *path.last().unwrap());
    }
    // REPORT is the end: nothing follows it.
    let tmp = estate_with_fresh_session();
    walk_checking_every_refusal(&tmp, paths[0]);
    for target in PHASES {
        err_text(&tmp, &["phase", "set", target]);
    }
}

/// `--force` lifts the transition graph except for the way into
/// EXECUTE, which is open only from AGREE and REFLECT.
#[test]
fn test_force_cannot_enter_execute_without_agree() {
    for from in ["orient", "plan", "replan", "report"] {
        let tmp = estate_with_fresh_session();
        if from != "orient" {
            ok_json(&tmp, &["--force", "phase", "set", from]);
        }
        let err = err_text(&tmp, &["--force", "phase", "set", "execute"]);
        assert!(
            err.contains(&format!("invalid phase transition: {from} -> execute")),
            "{from}: {err}"
        );
        assert!(err.contains("--force does not skip AGREE"), "{from}: {err}");
        assert_eq!(phase_of(&tmp), from);
    }
    // The forced route still passes AGREE, and --force lifts other edges.
    let tmp = estate_with_fresh_session();
    ok_json(&tmp, &["--force", "phase", "set", "agree"]);
    ok_json(&tmp, &["--force", "phase", "set", "execute"]);
    ok_json(&tmp, &["--force", "phase", "set", "report"]);
    ok_json(&tmp, &["--force", "phase", "set", "plan"]);
    assert_eq!(phase_of(&tmp), "plan");
}

/// Put `s1` in `phase`, going through AGREE where EXECUTE is involved.
fn enter(dir: &TempDir, phase: &str) {
    if phase == "execute" {
        ok_json(dir, &["--force", "phase", "set", "agree"]);
    }
    ok_json(dir, &["--force", "phase", "set", phase]);
    assert_eq!(phase_of(dir), phase);
}

/// A fresh estate with tree `k`, spec `k/s`, pending `t1` and
/// in-progress `t2`, and session `s1` in `phase`.
fn estate_in_phase(phase: &str) -> TempDir {
    let tmp = estate_with_fresh_session();
    ok_json(&tmp, &["--force", "tree", "add", "k", "--description", "d"]);
    ok_json(&tmp, &["--force", "spec", "add", "k/s", "--goal", "g"]);
    ok_json(&tmp, &["--force", "task", "add", "k/s", "pending one"]);
    ok_json(&tmp, &["--force", "task", "add", "k/s", "started one"]);
    ok_json(&tmp, &["--force", "task", "claim", "k/s", "t2"]);
    if phase != "orient" {
        enter(&tmp, phase);
    }
    tmp
}

/// Whether `phase` accepts the write, per the agreed table.
fn phase_accepts(phase: &str, write: &str) -> bool {
    match (phase, write) {
        (_, "outcome add") => true,
        ("orient" | "agree", _) => false,
        ("plan", w) => !["task claim", "task done", "task block"].contains(&w),
        ("execute", w) => ![
            "spec add",
            "task add",
            "task cancel",
            "task update",
            "task acceptance",
        ]
        .contains(&w),
        ("reflect", w) => ![
            "task claim",
            "task done",
            "task update",
            "task acceptance",
            "task add",
            "task cancel",
        ]
        .contains(&w),
        ("replan", w) => !["task claim", "task done"].contains(&w),
        ("report", w) => ["discovery add", "spec update"].contains(&w),
        _ => unreachable!(),
    }
}

/// Every writing command in every phase, without `--force`: accepted
/// exactly where the table says, and refused with a message naming the
/// phase, the command and the phases that accept it.
#[test]
fn test_every_write_in_every_phase() {
    let writes: [(&str, &[&str]); 16] = [
        ("tree add", &["tree", "add", "k2", "--description", "d"]),
        ("tree close", &["tree", "close", "k"]),
        ("spec add", &["spec", "add", "k/s2", "--goal", "g"]),
        ("spec update", &["spec", "update", "k/s", "--goal", "g2"]),
        ("task add", &["task", "add", "k/s", "new"]),
        (
            "task update",
            &["task", "update", "k/s", "t1", "--summary", "x"],
        ),
        ("task claim", &["task", "claim", "k/s", "t1"]),
        ("task done", &["task", "done", "k/s", "t2"]),
        ("task reset", &["task", "reset", "k/s", "t2"]),
        ("task block", &["task", "block", "k/s", "t1"]),
        ("task wait", &["task", "wait", "k/s", "t1", "--reason", "r"]),
        ("task cancel", &["task", "cancel", "k/s", "t1"]),
        (
            "task acceptance",
            &[
                "task",
                "acceptance",
                "k/s",
                "t1",
                "--criterion",
                "c",
                "--verify",
                "true",
            ],
        ),
        (
            "discovery add",
            &["discovery", "add", "k/s", "--finding", "f"],
        ),
        (
            "campaign add",
            &["campaign", "add", "k", "s", "--summary", "x"],
        ),
        (
            "outcome add",
            &["outcome", "add", "k/s", "--status", "deferred"],
        ),
    ];
    for phase in PHASES {
        for (name, args) in writes {
            // A fresh estate per cell, so an accepted write cannot
            // change what the next cell sees.
            let tmp = estate_in_phase(phase);
            let out = synth(&tmp)
                .args(["--session", "s1"])
                .args(args)
                .output()
                .unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            if phase_accepts(phase, name) {
                assert!(out.status.success(), "{name} in {phase} refused: {err}");
            } else {
                assert!(!out.status.success(), "{name} in {phase} was accepted");
                assert!(
                    err.contains(&format!(
                        "phase violation ({phase}): `{name}` is not accepted in {}; \
                         it is accepted in: ",
                        phase.to_uppercase()
                    )),
                    "{name} in {phase}: {err}"
                );
            }
        }
    }
}

/// The skill's worked example ends with `discovery add` in REPORT.
#[test]
fn test_report_accepts_closing_discovery_and_spec_update() {
    let tmp = estate_in_phase("report");
    ok_json(&tmp, &["discovery", "add", "k/s", "--finding", "shipped"]);
    ok_json(&tmp, &["outcome", "add", "k/s", "--status", "completed"]);
    ok_json(&tmp, &["spec", "update", "k/s", "--status", "done"]);
    assert_eq!(ok_json(&tmp, &["spec", "show", "k/s"])["status"], "done");
}

// -----------------------------------------------------------------------------
// plan-at-risk fires only when the agreed plan changed (enforcement t9)
// -----------------------------------------------------------------------------

/// Pin every live Task claim of the estate as `k/s`'s agree snapshot.
/// Claim IRIs come from `export`, the only command that exposes them.
fn pin_live_tasks(dir: &TempDir) {
    let export = ok_json(dir, &["export"]);
    let claims = export["claims_raw"].as_array().unwrap();
    let superseded: Vec<&str> = claims
        .iter()
        .filter_map(|c| c["synthesist:supersedes"].as_str())
        .collect();
    let live: Vec<&str> = claims
        .iter()
        .filter(|c| c["@type"] == "synthesist:Task")
        .filter_map(|c| c["@id"].as_str())
        .filter(|id| !superseded.contains(id))
        .collect();
    assert!(!live.is_empty());
    ok_json(
        dir,
        &["spec", "update", "k/s", "--agree-snapshot", &live.join(",")],
    );
}

fn risk_hits(dir: &TempDir) -> Vec<serde_json::Value> {
    let out = synth(dir)
        .args(["overlay", "run", "plan-at-risk"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    v["hits"].as_array().unwrap().clone()
}

/// A fresh estate with a three-task plan (t2 depends on t1, t1 has an
/// acceptance criterion, t3 is human-gated), pinned, agreed, and in
/// EXECUTE.
fn estate_with_agreed_plan() -> TempDir {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "first", "--files", "a.rs"]);
    ok_json(
        &tmp,
        &["task", "add", "k/s", "second", "--depends-on", "t1"],
    );
    ok_json(&tmp, &["task", "add", "k/s", "third", "--gate", "human"]);
    ok_json(
        &tmp,
        &[
            "task",
            "acceptance",
            "k/s",
            "t1",
            "--criterion",
            "c",
            "--verify",
            "true",
        ],
    );
    pin_live_tasks(&tmp);
    plan_to_execute(&tmp);
    assert!(risk_hits(&tmp).is_empty());
    tmp
}

/// Working the plan to completion, with detours through blocked,
/// waiting and reset, never flags it.
#[test]
fn test_plan_at_risk_is_quiet_through_a_full_run() {
    let tmp = estate_with_agreed_plan();
    let steps: [&[&str]; 13] = [
        &["task", "claim", "k/s", "t1"],
        &["task", "block", "k/s", "t1"],
        &["task", "reset", "k/s", "t1", "--reason", "unblocked"],
        &["task", "claim", "k/s", "t1"],
        &["task", "wait", "k/s", "t1", "--reason", "MR"],
        &["task", "reset", "k/s", "t1"],
        &["task", "claim", "k/s", "t1"],
        &["task", "done", "k/s", "t1"],
        &["task", "claim", "k/s", "t2"],
        &["task", "done", "k/s", "t2", "--skip-verify"],
        &["task", "claim", "k/s", "t3", "--approved-by", "josh"],
        &["task", "done", "k/s", "t3"],
        &["spec", "update", "k/s", "--goal", "same plan, new wording"],
    ];
    for step in steps {
        ok_json(&tmp, step);
        let hits = risk_hits(&tmp);
        assert!(hits.is_empty(), "after {step:?}: {hits:?}");
    }
    ok_json(&tmp, &["phase", "set", "reflect"]);
    ok_json(&tmp, &["discovery", "add", "k/s", "--finding", "done"]);
    assert!(risk_hits(&tmp).is_empty());
}

/// Each kind of change to a pinned task gives exactly one hit, which
/// names the task and what changed, and stays one hit as work and
/// further edits continue.
#[test]
fn test_plan_at_risk_one_hit_per_changed_task() {
    let cases: [(&[&str], &str, &str); 6] = [
        (
            &["task", "update", "k/s", "t2", "--summary", "other"],
            "changed",
            "summary",
        ),
        (
            &["task", "update", "k/s", "t2", "--description", "more"],
            "changed",
            "description",
        ),
        (
            &["task", "update", "k/s", "t2", "--depends-on", ""],
            "changed",
            "depends_on",
        ),
        (
            &["task", "update", "k/s", "t2", "--files", "x.rs"],
            "changed",
            "files",
        ),
        (
            &[
                "task",
                "acceptance",
                "k/s",
                "t2",
                "--criterion",
                "n",
                "--verify",
                "true",
            ],
            "changed",
            "acceptance",
        ),
        (
            &["task", "cancel", "k/s", "t2", "--reason", "no"],
            "cancelled",
            "",
        ),
    ];
    for (change, reason, field) in cases {
        let tmp = estate_with_agreed_plan();
        ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
        // The plan edit itself is refused in EXECUTE; --force stands in
        // for the REPLAN detour.
        let mut forced = vec!["--force"];
        forced.extend_from_slice(change);
        ok_json(&tmp, &forced);

        let hits = risk_hits(&tmp);
        assert_eq!(hits.len(), 1, "{change:?}: {hits:?}");
        let detail = &hits[0]["detail"];
        assert_eq!(detail["reason"], reason, "{change:?}");
        assert_eq!(detail["task_id"], "t2");
        assert_eq!(detail["spec_id"], "s");
        if !field.is_empty() {
            assert_eq!(detail["changed_fields"], serde_json::json!([field]));
        }

        // More progress, and a second edit of the same task, do not add
        // hits.
        ok_json(&tmp, &["task", "done", "k/s", "t1"]);
        if reason == "changed" {
            ok_json(
                &tmp,
                &["--force", "task", "update", "k/s", "t2", "--files", "y.rs"],
            );
        }
        assert_eq!(risk_hits(&tmp).len(), 1, "{change:?}");
    }
}

/// A task added after agreement is one hit, and `task ready` marks the
/// spec's ready tasks as at risk.
#[test]
fn test_plan_at_risk_flags_task_added_after_agreement() {
    let tmp = estate_with_agreed_plan();
    let ready = ok_json(&tmp, &["task", "ready", "k/s"]);
    assert!(ready["ready"][0].get("plan_at_risk").is_none(), "{ready}");

    ok_json(&tmp, &["--force", "task", "add", "k/s", "scope creep"]);
    let hits = risk_hits(&tmp);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["detail"]["reason"], "added");
    assert_eq!(hits[0]["detail"]["task_id"], "t4");

    // Claiming the added task keeps it at one hit.
    ok_json(&tmp, &["task", "claim", "k/s", "t4"]);
    assert_eq!(risk_hits(&tmp).len(), 1);
    let ready = ok_json(&tmp, &["task", "ready", "k/s"]);
    assert_eq!(ready["ready"][0]["plan_at_risk"], true, "{ready}");

    // Cancelling it again restores the agreed plan.
    ok_json(&tmp, &["--force", "task", "cancel", "k/s", "t4"]);
    assert!(risk_hits(&tmp).is_empty());
}

/// Earlier, superseded versions of the spec that carry the snapshot do
/// not repeat the hit, and updating the spec does not hide a change.
#[test]
fn test_plan_at_risk_reports_once_across_spec_versions() {
    let tmp = estate_with_agreed_plan();
    ok_json(&tmp, &["spec", "update", "k/s", "--goal", "g2"]);
    ok_json(
        &tmp,
        &[
            "--force",
            "task",
            "update",
            "k/s",
            "t2",
            "--summary",
            "other",
        ],
    );
    ok_json(&tmp, &["spec", "update", "k/s", "--goal", "g3"]);
    ok_json(&tmp, &["spec", "update", "k/s", "--constraints", "c"]);
    let hits = risk_hits(&tmp);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0]["detail"]["task_id"], "t2");
}

/// After a replan, pinning the new plan makes it the baseline.
#[test]
fn test_plan_at_risk_clears_when_the_new_plan_is_pinned() {
    let tmp = estate_with_agreed_plan();
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    ok_json(&tmp, &["phase", "set", "reflect"]);
    ok_json(&tmp, &["phase", "set", "replan"]);
    ok_json(
        &tmp,
        &["task", "update", "k/s", "t2", "--summary", "replanned"],
    );
    ok_json(&tmp, &["task", "add", "k/s", "new work"]);
    assert_eq!(risk_hits(&tmp).len(), 2);

    pin_live_tasks(&tmp);
    ok_json(&tmp, &["phase", "set", "agree"]);
    ok_json(&tmp, &["phase", "set", "execute"]);
    assert!(risk_hits(&tmp).is_empty());
    ok_json(&tmp, &["task", "done", "k/s", "t1"]);
    assert!(risk_hits(&tmp).is_empty());
}

// -----------------------------------------------------------------------------
// Estates written before the rules keep working (enforcement t10)
// -----------------------------------------------------------------------------

/// A private copy of `tests/data/estate-3.0.0-lax`: an estate written
/// by synthesist 3.0.0 holding every kind of history the current rules
/// refuse (see `generate.sh` there for its contents).
fn legacy_estate() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/estate-3.0.0-lax/claims");
    std::fs::create_dir_all(tmp.path().join("claims")).unwrap();
    copy_dir(&fixture, &tmp.path().join("claims"));
    tmp
}

fn read_json(dir: &TempDir, args: &[&str]) -> serde_json::Value {
    let out = synth(dir).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?} failed on the legacy estate: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// No read fails on history the rules would refuse today.
#[test]
fn test_legacy_estate_reads_still_work() {
    let tmp = legacy_estate();
    let status = read_json(&tmp, &["status"]);
    assert_eq!(status["claim_counts"]["task"], 16, "{status}");

    let tasks = read_json(&tmp, &["task", "list", "k/s"]);
    let by_id = |id: &str| -> String {
        tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap_or_else(|| panic!("{id} missing"))["status"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(by_id("t1"), "done");
    assert_eq!(by_id("t2"), "cancelled");
    assert_eq!(by_id("t3"), "done");
    assert_eq!(by_id("t4"), "pending");
    assert_eq!(by_id("t6"), "in_progress");

    // Orphans stay readable too.
    let orphan = read_json(&tmp, &["task", "show", "ghost/none", "t1"]);
    assert_eq!(orphan["status"], "pending");
    let found = read_json(&tmp, &["discovery", "list", "k/nospec"]);
    assert_eq!(found["discoveries"].as_array().unwrap().len(), 1);

    for args in [
        &["task", "ready", "k/s"][..],
        &["task", "list", "k/s", "--active", "--human"][..],
        &["spec", "show", "k/s"][..],
        &["tree", "list"][..],
        &["session", "list"][..],
        &["conflicts"][..],
        &["export"][..],
        &["overlay", "run", "plan-at-risk"][..],
    ] {
        let out = synth(&tmp).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// `check` passes on the legacy estate and reports each leftover as a
/// warning, never an error.
#[test]
fn test_check_warns_about_legacy_history() {
    let tmp = legacy_estate();
    let check = read_json(&tmp, &["check"]);
    assert_eq!(check["passed"], true, "{check}");
    assert_eq!(check["errors"], 0, "{check}");

    let issues = check["issues"].as_array().unwrap();
    assert!(issues.iter().all(|i| i["level"] == "warn"), "{check}");
    let messages = |kind: &str| -> Vec<String> {
        issues
            .iter()
            .filter(|i| i["kind"] == kind)
            .map(|i| i["message"].as_str().unwrap().to_string())
            .collect()
    };

    let steps = messages("illegal_transition");
    assert_eq!(steps.len(), 2, "{check}");
    assert!(
        steps[0].contains("task k/s/t1 went from pending to done"),
        "{steps:?}"
    );
    assert!(
        steps[1].contains("task k/s/t2 went from done to cancelled"),
        "{steps:?}"
    );

    assert_eq!(
        messages("done_with_unmet_dependencies"),
        ["task k/s/t3 is done but depends on: t4 is pending"]
    );

    let trees = messages("orphan_tree");
    assert_eq!(trees.len(), 1, "{check}");
    assert!(
        trees[0].starts_with("tree ghost has no Tree claim but 2 live claim(s)"),
        "{trees:?}"
    );
    let specs = messages("orphan_spec");
    assert_eq!(specs.len(), 1, "{check}");
    assert!(
        specs[0].starts_with("spec k/nospec has no Spec claim but 1 live claim(s)"),
        "{specs:?}"
    );
    assert_eq!(check["warnings"], 5, "{check}");
}

/// New writes on the legacy estate are judged against each task's
/// current status only: what is legal from here works, what is not is
/// refused, and the questionable past is left alone.
#[test]
fn test_new_writes_on_legacy_estate_follow_current_status() {
    let tmp = legacy_estate();
    // The fixture's session s1 belongs to its own writer; this writer
    // starts its own before it may write.
    let err = err_text(&tmp, &["--force", "task", "claim", "k/s", "t4"]);
    assert!(
        err.contains("session s1 was started by legacy, not by you (")
            && err.contains("Start your own with `synthesist session start s1`"),
        "{err}"
    );
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    // t4 is pending with no dependencies: the normal path works.
    ok_json(&tmp, &["--force", "task", "claim", "k/s", "t4"]);
    ok_json(&tmp, &["--force", "task", "done", "k/s", "t4"]);
    // t6 is in progress and owned by s1: s1 completes it.
    ok_json(&tmp, &["--force", "task", "done", "k/s", "t6"]);

    // t1 is done, however it got there: final.
    let err = err_text(&tmp, &["--force", "task", "cancel", "k/s", "t1"]);
    assert!(
        err.contains("task k/s/t1 is done; `task cancel` is accepted only from"),
        "{err}"
    );
    // t2 is cancelled: final.
    let err = err_text(&tmp, &["--force", "task", "claim", "k/s", "t2"]);
    assert!(err.contains("task k/s/t2 is cancelled"), "{err}");
    // No new claims under the parents that never existed.
    let err = err_text(&tmp, &["--force", "task", "add", "ghost/none", "more"]);
    assert!(err.contains("tree ghost does not exist"), "{err}");
    let err = err_text(
        &tmp,
        &["--force", "discovery", "add", "k/nospec", "--finding", "f"],
    );
    assert!(err.contains("spec k/nospec does not exist"), "{err}");

    // Creating the missing parents adopts the orphans and clears the
    // warnings about them.
    ok_json(
        &tmp,
        &["--force", "tree", "add", "ghost", "--description", "d"],
    );
    ok_json(
        &tmp,
        &["--force", "spec", "add", "ghost/none", "--goal", "g"],
    );
    ok_json(&tmp, &["--force", "spec", "add", "k/nospec", "--goal", "g"]);
    ok_json(&tmp, &["--force", "task", "claim", "ghost/none", "t1"]);
    let check = read_json(&tmp, &["check"]);
    let kinds: Vec<&str> = check["issues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    // t3's dependency t4 is done now, so only the two old steps remain.
    assert_eq!(
        kinds,
        ["illegal_transition", "illegal_transition"],
        "{check}"
    );
}

/// A freshly built estate that followed the rules has nothing to warn
/// about.
#[test]
fn test_check_is_clean_on_a_rule_following_estate() {
    let tmp = estate_with_agreed_plan();
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    ok_json(&tmp, &["task", "block", "k/s", "t1"]);
    ok_json(&tmp, &["task", "reset", "k/s", "t1"]);
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    ok_json(&tmp, &["task", "done", "k/s", "t1"]);
    ok_json(&tmp, &["task", "claim", "k/s", "t2"]);
    ok_json(&tmp, &["task", "done", "k/s", "t2"]);
    let check = read_json(&tmp, &["check"]);
    assert_eq!(check["warnings"], 0, "{check}");
    assert_eq!(check["errors"], 0, "{check}");
}

// -----------------------------------------------------------------------------
// Dependency lists are validated when written (enforcement t12)
// -----------------------------------------------------------------------------

/// `task add --depends-on` accepts only other existing tasks.
#[test]
fn test_task_add_refuses_bad_dependencies() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "first"]);

    let err = err_text(
        &tmp,
        &["task", "add", "k/s", "x", "--depends-on", "t1,t8,t9"],
    );
    assert!(
        err.contains("task k/s/t2 cannot depend on t8, t9: they do not exist in k/s."),
        "{err}"
    );
    assert!(err.contains("synthesist task list k/s"), "{err}");

    let err = err_text(&tmp, &["task", "add", "k/s", "x", "--depends-on", "t2"]);
    assert!(err.contains("task k/s/t2 cannot depend on itself"), "{err}");
    let err = err_text(
        &tmp,
        &[
            "task",
            "add",
            "k/s",
            "x",
            "--id",
            "own",
            "--depends-on",
            "own",
        ],
    );
    assert!(
        err.contains("task k/s/own cannot depend on itself"),
        "{err}"
    );

    // Nothing was written by the refused commands.
    let tasks = ok_json(&tmp, &["task", "list", "k/s"]);
    assert_eq!(tasks["tasks"].as_array().unwrap().len(), 1);

    // A diamond is fine.
    ok_json(&tmp, &["task", "add", "k/s", "left", "--depends-on", "t1"]);
    ok_json(&tmp, &["task", "add", "k/s", "right", "--depends-on", "t1"]);
    let join = ok_json(
        &tmp,
        &["task", "add", "k/s", "join", "--depends-on", "t2,t3"],
    );
    assert_eq!(join["depends_on"], serde_json::json!(["t2", "t3"]));
}

/// `task update --depends-on` applies the same rules and names the loop
/// a new edge would close.
#[test]
fn test_task_update_refuses_bad_dependencies() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "first"]);
    ok_json(
        &tmp,
        &["task", "add", "k/s", "second", "--depends-on", "t1"],
    );
    ok_json(&tmp, &["task", "add", "k/s", "third", "--depends-on", "t2"]);

    let err = err_text(&tmp, &["task", "update", "k/s", "t1", "--depends-on", "t3"]);
    assert!(
        err.contains(
            "task k/s/t1 cannot depend on t3: that would close the cycle t1 -> t3 -> t2 -> t1."
        ),
        "{err}"
    );
    let err = err_text(&tmp, &["task", "update", "k/s", "t2", "--depends-on", "t2"]);
    assert!(err.contains("task k/s/t2 cannot depend on itself"), "{err}");
    let err = err_text(&tmp, &["task", "update", "k/s", "t2", "--depends-on", "t7"]);
    assert!(
        err.contains("task k/s/t2 cannot depend on t7: it does not exist in k/s."),
        "{err}"
    );
    // --force overrides the phase gate, not the dependency rules.
    let err = err_text(
        &tmp,
        &[
            "--force",
            "task",
            "update",
            "k/s",
            "t1",
            "--depends-on",
            "t3",
        ],
    );
    assert!(err.contains("would close the cycle"), "{err}");

    assert_eq!(show(&tmp, "t1")["depends_on"], serde_json::json!([]));
    // A legal rewire still works.
    let t3 = ok_json(&tmp, &["task", "update", "k/s", "t3", "--depends-on", "t1"]);
    assert_eq!(t3["depends_on"], serde_json::json!(["t1"]));

    let check = ok_json(&tmp, &["check"]);
    assert_eq!(check["warnings"], 0, "{check}");
}

// -----------------------------------------------------------------------------
// A name is added once (enforcement t13)
// -----------------------------------------------------------------------------

/// `tree add` and `spec add` refuse a name that already exists instead
/// of appending a second live head.
#[test]
fn test_second_add_of_tree_or_spec_is_refused() {
    let tmp = estate_in_plan();

    let err = err_text(&tmp, &["tree", "add", "k", "--description", "again"]);
    assert!(
        err.contains("tree k already exists; `tree add` is accepted only for a new name."),
        "{err}"
    );
    let err = err_text(&tmp, &["spec", "add", "k/s", "--goal", "again"]);
    assert!(
        err.contains("spec k/s already exists; `spec add` is accepted only for a new id."),
        "{err}"
    );
    assert!(err.contains("synthesist spec update k/s"), "{err}");
    // --force overrides the phase gate, not this.
    let err = err_text(&tmp, &["--force", "spec", "add", "k/s", "--goal", "again"]);
    assert!(err.contains("spec k/s already exists"), "{err}");

    // The same spec id under another tree is a different spec.
    ok_json(&tmp, &["tree", "add", "other", "--description", "d"]);
    ok_json(&tmp, &["spec", "add", "other/s", "--goal", "g"]);

    // A closed tree keeps its name; the way back is `tree reopen`.
    ok_json(&tmp, &["tree", "close", "other"]);
    let err = err_text(&tmp, &["tree", "add", "other", "--description", "d"]);
    assert!(
        err.contains("tree other already exists and is closed")
            && err.contains("Reopen it with `synthesist tree reopen other`"),
        "{err}"
    );

    let trees = ok_json(&tmp, &["tree", "list", "--include-closed"]);
    assert_eq!(trees["trees"].as_array().unwrap().len(), 2, "{trees}");
    let check = ok_json(&tmp, &["check"]);
    assert_eq!(check["warnings"], 0, "{check}");
}

// -----------------------------------------------------------------------------
// Bulk reset is recorded under the caller (enforcement t14)
// -----------------------------------------------------------------------------

fn log_lines(dir: &TempDir, session: &str) -> usize {
    let suffix = format!("-{session}");
    std::fs::read_dir(dir.path().join("claims"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(&suffix))
        .map(|e| {
            std::fs::read_to_string(e.path().join("log.jsonl"))
                .unwrap_or_default()
                .lines()
                .count()
        })
        .sum()
}

fn run_as(dir: &TempDir, session: &str, args: &[&str]) -> (bool, String, String) {
    let out = synth(dir)
        .args(["--session", session])
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// `task reset --owned-by <session>` resets another session's tasks,
/// needs --force, and is written and phase-gated as the caller.
#[test]
fn test_bulk_reset_of_another_session_is_attributed_to_the_caller() {
    let tmp = estate_with_task_in("in_progress");
    ok_json(&tmp, &["--force", "task", "add", "k/s", "second"]);
    ok_json(&tmp, &["--force", "task", "claim", "k/s", "t2"]);
    assert_eq!(show(&tmp, "t1")["owner"], "s1");

    synth(&tmp)
        .args(["session", "start", "s2"])
        .assert()
        .success();
    // s2 is in ORIENT: the phase gate judges the caller, not s1.
    let (ok, _, err) = run_as(&tmp, "s2", &["task", "reset", "--owned-by", "s1"]);
    assert!(!ok);
    assert!(
        err.contains("phase violation (orient): `task reset`"),
        "{err}"
    );

    assert!(forced_as(&tmp, "s2", &["phase", "set", "agree"]).0);
    assert!(run_as(&tmp, "s2", &["phase", "set", "execute"]).0);

    // Nothing of its own to reset.
    let (ok, out, err) = run_as(&tmp, "s2", &["task", "reset"]);
    assert!(ok, "{err}");
    let own: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(own["reset"], serde_json::json!([]));
    assert_eq!(own["owned_by"], "s2");

    // Another session's tasks are a takeover.
    let (ok, _, err) = run_as(&tmp, "s2", &["task", "reset", "--owned-by", "s1"]);
    assert!(!ok);
    assert!(
        err.contains("task k/s/t1 already owned by s1") && err.contains("--force"),
        "{err}"
    );
    assert_eq!(show(&tmp, "t1")["status"], "in_progress");

    let (s1_before, s2_before) = (log_lines(&tmp, "s1"), log_lines(&tmp, "s2"));
    let (ok, out, err) = forced_as(
        &tmp,
        "s2",
        &[
            "task",
            "reset",
            "--owned-by",
            "s1",
            "--reason",
            "s1 crashed",
        ],
    );
    assert!(ok, "{err}");
    let bulk: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(bulk["owned_by"], "s1");
    assert_eq!(bulk["reset_by"], "s2");
    let reset = bulk["reset"].as_array().unwrap();
    assert_eq!(reset.len(), 2, "{bulk}");
    for (task, id) in reset.iter().zip(["t1", "t2"]) {
        assert_eq!(task["id"], id);
        assert_eq!(task["status"], "pending");
        assert_eq!(task["previous_owner"], "s1");
        assert_eq!(task["reset_reason"], "s1 crashed");
        assert!(task.get("owner").is_none(), "{task}");
    }
    // The claims went to s2's log; s1's is untouched.
    assert_eq!(log_lines(&tmp, "s1"), s1_before);
    assert_eq!(log_lines(&tmp, "s2"), s2_before + 2);
    // previous_owner is output only.
    assert!(show(&tmp, "t1").get("previous_owner").is_none());
}

/// A bulk reset and a named task are different commands.
#[test]
fn test_reset_rejects_mixed_forms() {
    let tmp = estate_with_task_in("in_progress");
    let err = err_text(
        &tmp,
        &["--force", "task", "reset", "k/s", "t1", "--owned-by", "s1"],
    );
    assert!(
        err.contains("--owned-by") && err.contains("cannot be used with"),
        "{err}"
    );
    let err = err_text(&tmp, &["--force", "task", "reset", "k/s"]);
    assert!(err.contains("TASK_ID"), "{err}");
    assert_eq!(show(&tmp, "t1")["status"], "in_progress");
}

// -----------------------------------------------------------------------------
// Only a started, open session may write (enforcement t15)
// -----------------------------------------------------------------------------

/// Writes from a session that was never started, is closed, or has an
/// empty id are refused, with or without --force. Reads are unaffected.
#[test]
fn test_writes_need_a_started_open_session() {
    let tmp = estate_in_plan();

    for args in [
        &["tree", "add", "x", "--description", "d"][..],
        &["task", "add", "k/s", "x"][..],
        &["discovery", "add", "k/s", "--finding", "f"][..],
        &["outcome", "add", "k/s", "--status", "completed"][..],
        &["phase", "set", "plan"][..],
    ] {
        let (ok, _, err) = forced_as(&tmp, "ghost", args);
        assert!(!ok, "{args:?}");
        assert!(
            err.contains("session ghost was never started")
                && err.contains("synthesist session start ghost"),
            "{args:?}: {err}"
        );
        assert!(err.contains(&format!("`{} {}`", args[0], args[1])), "{err}");
    }
    let (ok, _, err) = forced_as(&tmp, "", &["task", "add", "k/s", "x"]);
    assert!(!ok);
    assert!(err.contains("session id is empty"), "{err}");

    // Reads do not need a session at all.
    ok_json(&tmp, &["task", "list", "k/s"]);
    assert!(run_as(&tmp, "ghost", &["task", "list", "k/s"]).0);
    assert!(run_as(&tmp, "ghost", &["phase", "show"]).0);

    // Nothing was written under the ghost session.
    assert_eq!(log_lines(&tmp, "ghost"), 0);

    // Closing ends the right to write; starting again restores it.
    ok_json(&tmp, &["task", "add", "k/s", "before close"]);
    synth(&tmp)
        .args(["session", "close", "s1"])
        .assert()
        .success();
    let err = err_text(&tmp, &["--force", "task", "add", "k/s", "after close"]);
    assert!(
        err.contains(
            "session s1 is closed; `task add` is accepted only from a started, open session"
        ),
        "{err}"
    );
    synth(&tmp)
        .args(["session", "start", "s1"])
        .assert()
        .success();
    ok_json(&tmp, &["--force", "task", "add", "k/s", "after restart"]);

    let check = ok_json(&tmp, &["check"]);
    assert_eq!(check["warnings"], 0, "{check}");
}

/// `session start` refuses an id this writer already has open; another
/// writer's session with the same id is a different session.
#[test]
fn test_session_start_refuses_an_open_id() {
    let tmp = estate_with_fresh_session();
    let out = synth(&tmp)
        .args(["session", "start", "s1"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("session s1 is already open; `session start` is accepted only for a session that is not open"),
        "{err}"
    );
    let empty = synth(&tmp).args(["session", "start", ""]).output().unwrap();
    assert!(!empty.status.success());

    // Another user may start the same id, and each writes under its own.
    synth(&tmp)
        .env("USER", "someone-else")
        .args(["session", "start", "s1"])
        .assert()
        .success();
    let sessions = ok_json(&tmp, &["session", "list"]);
    assert_eq!(
        sessions["sessions"].as_array().unwrap().len(),
        2,
        "{sessions}"
    );

    // A user who has not started it cannot borrow it.
    let out = synth(&tmp)
        .env("USER", "third-user")
        .args(["--session", "s1", "--force", "tree", "add", "k"])
        .args(["--description", "d"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    // The starters are listed by name; this machine's own user name is
    // one of them, so do not depend on where it sorts.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("session s1 was started by ")
            && err.contains("someone-else")
            && err.contains("not by you (third-user); `tree add` is accepted only"),
        "{err}"
    );
}

/// `session close` is refused while the session owns in_progress work.
#[test]
fn test_session_close_refuses_while_tasks_are_in_progress() {
    let tmp = estate_with_task_in("in_progress");
    ok_json(&tmp, &["--force", "task", "add", "k/s", "second"]);
    ok_json(&tmp, &["--force", "task", "claim", "k/s", "t2"]);

    let out = synth(&tmp)
        .args(["--force", "session", "close", "s1"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("session s1 still owns 2 in_progress task(s): k/s/t1, k/s/t2")
            && err.contains("`synthesist --force task reset --owned-by s1`"),
        "{err}"
    );
    // Still open, still able to write.
    ok_json(&tmp, &["--force", "task", "reset"]);
    synth(&tmp)
        .args(["session", "close", "s1"])
        .assert()
        .success();
    let status = ok_json(&tmp, &["session", "status", "s1"]);
    assert_eq!(status["status"], "closed");
}

// -----------------------------------------------------------------------------
// Links to other specs must resolve (enforcement t16)
// -----------------------------------------------------------------------------

/// `outcome add --linked-spec` accepts only another existing spec.
#[test]
fn test_outcome_linked_spec_must_exist() {
    let tmp = estate_in_plan();
    let superseded = ["outcome", "add", "k/s", "--status", "superseded_by"];

    let err = err_text(
        &tmp,
        &[&superseded[..], &["--linked-spec", "k/gone"]].concat(),
    );
    assert!(
        err.contains("outcome for k/s cannot link to k/gone: that spec does not exist."),
        "{err}"
    );
    let err = err_text(
        &tmp,
        &[&superseded[..], &["--linked-spec", "nowhere/s"]].concat(),
    );
    assert!(err.contains("cannot link to nowhere/s"), "{err}");
    for own in ["k/s", "s"] {
        let err = err_text(&tmp, &[&superseded[..], &["--linked-spec", own]].concat());
        assert!(
            err.contains("outcome for k/s cannot link to its own spec"),
            "{err}"
        );
    }
    let err = err_text(
        &tmp,
        &[
            &["--force"][..],
            &superseded[..],
            &["--linked-spec", "k/gone"],
        ]
        .concat(),
    );
    assert!(err.contains("that spec does not exist"), "{err}");
    let none = ok_json(&tmp, &["outcome", "list", "k/s"]);
    assert_eq!(none["outcomes"].as_array().unwrap().len(), 0);

    ok_json(&tmp, &["spec", "add", "k/next", "--goal", "g"]);
    ok_json(
        &tmp,
        &[&superseded[..], &["--linked-spec", "k/next"]].concat(),
    );
    // A bare id means the same tree.
    ok_json(
        &tmp,
        &[&superseded[..], &["--linked-spec", "next"]].concat(),
    );
    let check = ok_json(&tmp, &["check"]);
    assert_eq!(check["warnings"], 0, "{check}");
}

/// `campaign add --blocked-by` accepts only other specs of the tree
/// that exist or already have a campaign entry.
#[test]
fn test_campaign_blockers_must_exist() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["spec", "add", "k/first", "--goal", "g"]);

    let err = err_text(
        &tmp,
        &[
            "campaign",
            "add",
            "k",
            "s",
            "--blocked-by",
            "first,gone,nope",
        ],
    );
    assert!(
        err.contains("campaign entry k/s cannot be blocked by gone, nope: no such spec or campaign entry in tree k."),
        "{err}"
    );
    let err = err_text(&tmp, &["campaign", "add", "k", "s", "--blocked-by", "s"]);
    assert!(
        err.contains("campaign entry k/s cannot be blocked by itself"),
        "{err}"
    );
    let listed = ok_json(&tmp, &["campaign", "list", "k"]);
    assert!(!listed.to_string().contains("\"s\""), "{listed}");

    // An existing spec and a planned one (backlog entry) both count.
    ok_json(
        &tmp,
        &[
            "campaign",
            "add",
            "k",
            "planned",
            "--backlog",
            "--title",
            "later",
        ],
    );
    ok_json(
        &tmp,
        &["campaign", "add", "k", "s", "--blocked-by", "first,planned"],
    );
    let check = ok_json(&tmp, &["check"]);
    assert_eq!(check["warnings"], 0, "{check}");
}

// -----------------------------------------------------------------------------
// The skill's worked example runs as written (enforcement t20)
// -----------------------------------------------------------------------------

/// Extract the worked example from `synthesist skill` and run it, line
/// for line, in a fresh directory. The only line left out is the
/// agree-snapshot pin, whose argument is a placeholder. If a rule
/// changes and the example is not updated, this fails.
#[test]
fn test_skill_worked_example_runs_as_written() {
    let bin = assert_cmd::cargo::cargo_bin("synthesist");
    let skill = std::process::Command::new(&bin)
        .arg("skill")
        .env("SYNTHESIST_OFFLINE", "1")
        .output()
        .unwrap();
    assert!(skill.status.success());
    let skill = String::from_utf8(skill.stdout).unwrap();

    let section = skill
        .split("## Worked Example: Full Session Lifecycle")
        .nth(1)
        .expect("worked example section");
    let example = section
        .split("```bash\n")
        .nth(1)
        .and_then(|rest| rest.split("\n```").next())
        .expect("bash block in the worked example");
    assert!(example.contains("synthesist session start"), "{example}");
    assert!(example.contains("--approved-by"), "{example}");

    let placeholder = "--agree-snapshot <claim-iris>";
    assert_eq!(example.matches(placeholder).count(), 1, "{example}");
    let runnable: String = example
        .lines()
        .filter(|line| !line.contains(placeholder))
        .map(|line| format!("{line}\n"))
        .collect();
    assert!(
        !runnable.contains('<'),
        "unexpected placeholder: {runnable}"
    );

    let tmp = tempfile::tempdir().unwrap();
    let script = format!("set -eu\nsynthesist() {{ \"$SYN\" \"$@\"; }}\n{runnable}");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&script)
        .current_dir(tmp.path())
        .env("SYN", &bin)
        .env("SYNTHESIST_OFFLINE", "1")
        .env_remove("SYNTHESIST_DIR")
        .env_remove("SYNTHESIST_SESSION")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "the worked example failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // It leaves a finished, clean estate behind.
    let tasks = ok_json(&tmp, &["task", "list", "upstream/auth"]);
    let statuses: Vec<&str> = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["done", "done", "done"], "{tasks}");
    let check = ok_json(&tmp, &["check"]);
    assert_eq!(check["errors"], 0, "{check}");
    assert_eq!(check["warnings"], 0, "{check}");
    let session = ok_json(&tmp, &["session", "status", "research"]);
    assert_eq!(session["status"], "closed");
}

/// Every error the skill quotes as an example is one the binary
/// actually prints.
#[test]
fn test_skill_error_examples_are_real() {
    let bin = assert_cmd::cargo::cargo_bin("synthesist");
    let skill = std::process::Command::new(&bin)
        .arg("skill")
        .env("SYNTHESIST_OFFLINE", "1")
        .output()
        .unwrap();
    let skill = String::from_utf8(skill.stdout).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    synth(&tmp).args(["init"]).assert().success();
    synth(&tmp)
        .args(["session", "start", "research"])
        .assert()
        .success();
    let run = |session: &str, args: &[&str]| -> String {
        let out = synth(&tmp)
            .args(["--session", session])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stderr).trim().to_string()
    };
    let quoted = |err: &str| {
        assert!(err.starts_with("error: "), "{err}");
        // The one varying part of any quoted error is a date.
        let marker = "last wrote on ";
        let err = &match err.find(marker) {
            Some(at) => {
                let date = at + marker.len();
                format!("{}<date>{}", &err[..date], &err[date + 10..])
            }
            None => err.to_string(),
        };
        assert!(
            skill.contains(err.as_str()),
            "the skill does not quote this error verbatim:\n{err}"
        );
    };

    assert_eq!(run("research", &["phase", "set", "plan"]), "");
    run(
        "research",
        &["tree", "add", "upstream", "--description", "d"],
    );
    run("research", &["spec", "add", "upstream/auth", "--goal", "g"]);
    run("research", &["task", "add", "upstream/auth", "one"]);
    run(
        "research",
        &["task", "add", "upstream/auth", "two", "--depends-on", "t1"],
    );
    run(
        "research",
        &["task", "add", "upstream/auth", "three", "--gate", "human"],
    );
    quoted(&run("research", &["task", "claim", "upstream/auth", "t1"]));
    quoted(&run("research", &["phase", "set", "execute"]));
    run("research", &["phase", "set", "agree"]);
    run("research", &["phase", "set", "execute"]);
    quoted(&run("research", &["task", "claim", "upstream/auth", "t2"]));
    quoted(&run("research", &["task", "claim", "upstream/auth", "t3"]));
    quoted(&run("ghost", &["task", "claim", "upstream/auth", "t1"]));
    assert_eq!(
        run("research", &["task", "claim", "upstream/auth", "t1"]),
        ""
    );
    quoted(&run("research", &["task", "claim", "upstream/auth", "t1"]));

    synth(&tmp)
        .args(["session", "start", "factory-02"])
        .assert()
        .success();
    run("factory-02", &["--force", "phase", "set", "agree"]);
    run("factory-02", &["phase", "set", "execute"]);
    quoted(&run("factory-02", &["task", "done", "upstream/auth", "t1"]));
}

// -----------------------------------------------------------------------------
// Refusals direct the agent to the legal path (enforcement t21)
// -----------------------------------------------------------------------------

/// Run the `synthesist ...` commands a refusal prints, in order, as the
/// same session. Returns how many it ran.
fn follow_directions(dir: &TempDir, session: &str, error: &str) -> usize {
    let mut ran = 0;
    for piece in error.split('`').skip(1).step_by(2) {
        let Some(args) = piece.strip_prefix("synthesist ") else {
            continue;
        };
        if args.contains('<') {
            continue;
        }
        let args: Vec<&str> = args.split_whitespace().collect();
        let (ok, _, err) = run_as(dir, session, &args);
        assert!(ok, "directed command `{piece}` failed: {err}");
        ran += 1;
    }
    ran
}

/// A waiting task cannot be completed directly; the refusal prints the
/// commands that get it there, and running exactly those works.
#[test]
fn test_waiting_task_refusal_gives_a_route_that_works() {
    let tmp = estate_with_task_in("waiting");
    enter(&tmp, "execute");
    let err = err_text(&tmp, &["task", "done", "k/s", "t1"]);
    assert!(
        err.contains(
            "task k/s/t1 is waiting; `task done` is accepted only from: in_progress. \
             To get there, run `synthesist task reset k/s t1`, then \
             `synthesist task claim k/s t1`; then run `task done` again."
        ),
        "{err}"
    );
    assert_eq!(follow_directions(&tmp, "s1", &err), 2);
    ok_json(&tmp, &["task", "done", "k/s", "t1"]);
    assert_eq!(show(&tmp, "t1")["status"], "done");
}

/// A fresh session cannot jump into EXECUTE to resume agreed work; the
/// refusal prints the phase path, and walking it works.
#[test]
fn test_resuming_in_a_new_session_is_directed_through_agree() {
    let tmp = estate_with_agreed_plan();
    synth(&tmp)
        .args(["session", "start", "resume"])
        .assert()
        .success();
    for force in [false, true] {
        let mut args = vec!["phase", "set", "execute"];
        if force {
            args.insert(0, "--force");
        }
        let (ok, _, err) = run_as(&tmp, "resume", &args);
        assert!(!ok);
        assert!(
            err.contains("Legal path: orient -> plan -> agree -> execute")
                && err.contains("AGREE is the human's approval of the plan"),
            "{err}"
        );
    }
    for phase in ["plan", "agree", "execute"] {
        let (ok, _, err) = run_as(&tmp, "resume", &["phase", "set", phase]);
        assert!(ok, "{phase}: {err}");
    }
    let (ok, _, err) = run_as(&tmp, "resume", &["task", "claim", "k/s", "t1"]);
    assert!(ok, "{err}");
}

/// A plan change attempted during EXECUTE is refused with the path to
/// REPLAN and the reminder that the human must agree again.
#[test]
fn test_plan_change_in_execute_is_directed_to_replan() {
    let tmp = estate_with_agreed_plan();
    for args in [
        &["task", "update", "k/s", "t1", "--summary", "x"][..],
        &["task", "add", "k/s", "new"][..],
        &["task", "cancel", "k/s", "t1"][..],
    ] {
        let err = err_text(&tmp, args);
        assert!(
            err.contains("Path from here: execute -> reflect -> replan.")
                && err.contains("the human must agree again before work resumes"),
            "{args:?}: {err}"
        );
    }
    // Walking the path makes the change acceptable.
    ok_json(&tmp, &["phase", "set", "reflect"]);
    ok_json(&tmp, &["phase", "set", "replan"]);
    ok_json(&tmp, &["task", "add", "k/s", "new"]);
}

/// The ownership refusal says what state the owning session is in.
#[test]
fn test_ownership_refusal_describes_the_owning_session() {
    let tmp = estate_with_task_in("in_progress");
    ok_json(&tmp, &["--force", "task", "add", "k/s", "second"]);
    synth(&tmp)
        .args(["session", "start", "s2"])
        .assert()
        .success();
    assert!(forced_as(&tmp, "s2", &["phase", "set", "agree"]).0);
    assert!(run_as(&tmp, "s2", &["phase", "set", "execute"]).0);

    let (_, _, err) = run_as(&tmp, "s2", &["task", "done", "k/s", "t1"]);
    assert!(
        err.contains("already owned by s1")
            && err.contains("Session s1 is still open and last wrote on 20")
            && err.contains(": check with whoever is running it"),
        "{err}"
    );

    // Release s1's work so it can close.
    assert!(forced_as(&tmp, "s2", &["task", "reset", "--owned-by", "s1"]).0);
    synth(&tmp)
        .args(["session", "close", "s1"])
        .assert()
        .success();
    // A session parks a task as waiting and closes: the task is now
    // owned by a session that will never come back for it.
    synth(&tmp)
        .args(["session", "start", "gone"])
        .assert()
        .success();
    assert!(forced_as(&tmp, "gone", &["phase", "set", "agree"]).0);
    assert!(run_as(&tmp, "gone", &["phase", "set", "execute"]).0);
    assert!(run_as(&tmp, "gone", &["task", "claim", "k/s", "t1"]).0);
    assert!(
        forced_as(
            &tmp,
            "gone",
            &["task", "wait", "k/s", "t1", "--reason", "r"]
        )
        .0
    );
    synth(&tmp)
        .args(["session", "close", "gone"])
        .assert()
        .success();
    let (_, _, err) = run_as(&tmp, "s2", &["task", "reset", "k/s", "t1"]);
    assert!(
        err.contains("Session gone is closed, so it will not finish the task. Pass --force"),
        "{err}"
    );
    assert!(forced_as(&tmp, "s2", &["task", "reset", "k/s", "t1"]).0);
    assert_eq!(show(&tmp, "t1")["status"], "pending");
}

/// The human-gate refusal tells the agent to ask.
#[test]
fn test_gate_refusal_tells_the_agent_to_ask() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "gated", "--gate", "human"]);
    plan_to_execute(&tmp);
    let err = err_text(&tmp, &["task", "claim", "k/s", "t1"]);
    assert!(
        err.ends_with("Stop and ask the human; do not supply a name yourself.\n")
            || err
                .trim_end()
                .ends_with("Stop and ask the human; do not supply a name yourself."),
        "{err}"
    );
}

// -----------------------------------------------------------------------------
// Every legacy state has a way out (enforcement t23)
// -----------------------------------------------------------------------------

/// A closed tree refuses new work and says how to reopen it; after
/// `tree reopen` the same command is accepted.
#[test]
fn test_closed_tree_can_be_reopened() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["tree", "close", "k"]);
    let err = err_text(&tmp, &["task", "add", "k/s", "more"]);
    assert!(
        err.contains("tree k is closed") && err.contains("`synthesist tree reopen k`"),
        "{err}"
    );
    let out = ok_json(&tmp, &["tree", "reopen", "k"]);
    assert_eq!(out["reopened"], true);
    ok_json(&tmp, &["task", "add", "k/s", "more"]);
    let trees = read_json(&tmp, &["tree", "list"]);
    assert_eq!(trees["trees"].as_array().unwrap().len(), 1);
    assert_eq!(trees["trees"][0]["description"], "d");

    // Closing and reopening again still works, and leaves one head.
    ok_json(&tmp, &["tree", "close", "k"]);
    ok_json(&tmp, &["tree", "reopen", "k"]);
    assert_eq!(
        read_json(&tmp, &["tree", "list", "--include-closed"])["trees"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let err = err_text(&tmp, &["tree", "reopen", "k"]);
    assert!(
        err.contains("tree k is open") && err.contains("nothing to do"),
        "{err}"
    );
    let err = err_text(&tmp, &["tree", "reopen", "nope"]);
    assert!(
        err.contains("tree nope does not exist")
            && err.contains("`synthesist tree add nope --description <text>`"),
        "{err}"
    );
}

/// An estate where two writers each added tree `k` and spec `k/s`, so
/// both have two live heads. Session `s1` (this user) is in PLAN.
fn estate_with_duplicate_heads() -> TempDir {
    let tmp = estate_in_plan();
    let other = tempfile::tempdir().unwrap();
    let theirs = |args: &[&str]| {
        synth(&other)
            .env("USER", "someone-else")
            .args(args)
            .assert()
            .success();
    };
    theirs(&["init"]);
    theirs(&["session", "start", "theirs"]);
    theirs(&[
        "--session",
        "theirs",
        "--force",
        "tree",
        "add",
        "k",
        "--description",
        "their tree",
    ]);
    theirs(&[
        "--session",
        "theirs",
        "--force",
        "spec",
        "add",
        "k/s",
        "--goal",
        "their goal",
    ]);
    for entry in std::fs::read_dir(other.path().join("claims")).unwrap() {
        let entry = entry.unwrap();
        if entry.path().join("log.jsonl").is_file() {
            let target = tmp.path().join("claims").join(entry.file_name());
            std::fs::create_dir_all(&target).unwrap();
            std::fs::copy(entry.path().join("log.jsonl"), target.join("log.jsonl")).unwrap();
        }
    }
    let _ = std::fs::remove_file(tmp.path().join("claims/_view.gamma"));
    tmp
}

fn warnings_of(dir: &TempDir, kind: &str) -> Vec<String> {
    read_json(dir, &["check"])["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == kind)
        .map(|i| i["message"].as_str().unwrap().to_string())
        .collect()
}

/// Duplicate heads are collapsed by the commands the warning names, and
/// the warning goes away.
#[test]
fn test_duplicate_heads_can_be_collapsed() {
    let tmp = estate_with_duplicate_heads();
    let before = warnings_of(&tmp, "duplicate_head");
    assert_eq!(before.len(), 2, "{before:?}");
    let tree_warning = before.iter().find(|m| m.starts_with("tree k ")).unwrap();
    let spec_warning = before.iter().find(|m| m.starts_with("spec k/s ")).unwrap();
    assert!(
        spec_warning.contains("collapse them with `synthesist spec update k/s`"),
        "{spec_warning}"
    );

    // The spec: the printed command, which names no field, leaves one
    // head built on the newest one (theirs, written after ours).
    assert_eq!(follow_directions(&tmp, "s1", spec_warning), 1);
    assert!(
        warnings_of(&tmp, "duplicate_head")
            .iter()
            .all(|m| !m.starts_with("spec ")),
    );
    // With one head and no field there is nothing to update.
    let err = err_text(&tmp, &["spec", "update", "k/s"]);
    assert!(err.contains("no fields to update"), "{err}");
    assert_eq!(
        read_json(&tmp, &["spec", "show", "k/s"])["goal"],
        "their goal"
    );
    assert_eq!(
        read_json(&tmp, &["spec", "list", "k"])["specs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // A later update has nothing left to collapse.
    let out = ok_json(&tmp, &["spec", "update", "k/s", "--constraints", "c"]);
    assert!(out.get("collapsed_heads").is_none());

    // The tree: run the command the warning prints.
    assert_eq!(
        follow_directions(&tmp, "s1", tree_warning),
        1,
        "{tree_warning}"
    );
    assert!(warnings_of(&tmp, "duplicate_head").is_empty());
    // The tree is still open and still accepts work.
    ok_json(&tmp, &["task", "add", "k/s", "after the collapse"]);
    assert_eq!(read_json(&tmp, &["check"])["passed"], true);
}

/// Work left in progress by an open session of another user can be
/// released by anyone, using the command `session close` prints, and
/// the session can then be closed.
#[test]
fn test_abandoned_session_can_be_released_and_closed_by_anyone() {
    let tmp = estate_with_task_in("in_progress");
    let as_other = |args: &[&str]| {
        let out = synth(&tmp)
            .env("USER", "someone-else")
            .args(args)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };
    assert!(as_other(&["session", "start", "rescue"]).0);
    let (ok, err) = as_other(&["session", "close", "s1"]);
    assert!(!ok);
    assert!(
        err.contains(
            "release them from any open session with `synthesist --force task reset --owned-by s1`"
        ),
        "{err}"
    );
    let (ok, err) = as_other(&[
        "--session",
        "rescue",
        "--force",
        "task",
        "reset",
        "--owned-by",
        "s1",
    ]);
    assert!(ok, "{err}");
    let (ok, err) = as_other(&["session", "close", "s1"]);
    assert!(ok, "{err}");
    assert_eq!(show(&tmp, "t1")["status"], "pending");
}

// -----------------------------------------------------------------------------
// An upgrading agent is told what to do (enforcement t24)
// -----------------------------------------------------------------------------

/// Run a command on `dir` as another user's session `mine`.
fn upgrader(dir: &TempDir, args: &[&str]) -> (bool, String, String) {
    let out = synth(dir)
        .env("USER", "upgrader")
        .args(["--session", "mine"])
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn upgrader_ok(dir: &TempDir, args: &[&str]) -> serde_json::Value {
    let (ok, out, err) = upgrader(dir, args);
    assert!(ok, "{args:?}: {err}");
    serde_json::from_str(&out).unwrap()
}

/// Every warning `check` prints on the 3.0.0 estate says what to do,
/// and the output points at the guide.
#[test]
fn test_check_warnings_carry_an_action() {
    let tmp = legacy_estate();
    let check = read_json(&tmp, &["check"]);
    assert_eq!(check["passed"], true);
    let warnings: Vec<&serde_json::Value> = check["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["level"] == "warn")
        .collect();
    assert!(!warnings.is_empty());
    for warning in &warnings {
        assert!(warning["action"].is_string(), "{warning}");
        assert!(warning["needs_action"].is_boolean(), "{warning}");
    }
    let summary = check["summary"].as_array().unwrap();
    let total: u64 = summary
        .iter()
        .map(|row| row["count"].as_u64().unwrap())
        .sum();
    assert_eq!(total as usize, warnings.len());
    // Kinds that block work come first.
    let flags: Vec<bool> = summary
        .iter()
        .map(|row| row["needs_action"].as_bool().unwrap())
        .collect();
    let mut sorted = flags.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(flags, sorted);
    assert!(
        check["guide"]
            .as_str()
            .unwrap()
            .contains("synthesist check --help")
    );

    // `status` lists only what blocks work.
    let status = read_json(&tmp, &["status"]);
    let attention = status["needs_attention"].as_array().unwrap();
    assert!(!attention.is_empty());
    assert!(attention.iter().all(|i| i["needs_action"] == true));

    // A clean estate's status and check carry none of it.
    let clean = estate_in_plan();
    assert!(
        read_json(&clean, &["status"])
            .get("needs_attention")
            .is_none()
    );
    assert!(read_json(&clean, &["check"]).get("summary").is_none());
}

/// The guide is printed by the binary and quoted by the skill.
#[test]
fn test_upgrade_guide_is_in_help_and_skill() {
    let tmp = tempfile::tempdir().unwrap();
    let text = |args: &[&str]| {
        let out = synth(&tmp).args(args).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let help = text(&["check", "--help"]);
    let skill = text(&["skill"]);
    for line in [
        "Nothing has to be migrated.",
        "| A closed tree still needs work | `synthesist tree reopen <name>`. |",
        "| A waiting or blocked task that is in fact finished | `task reset`, `task claim`, `task done`. |",
    ] {
        assert!(help.contains(line), "check --help lacks: {line}");
        assert!(skill.contains(line), "skill lacks: {line}");
    }
    assert!(skill.contains("### Working on an estate written before these rules"));
}

/// A new user arrives at the 3.0.0 estate and gets everything moving
/// using only the exits the guide documents. Afterwards nothing in
/// `check` needs action.
#[test]
fn test_legacy_estate_is_worked_using_documented_exits() {
    let tmp = legacy_estate();

    // An unstarted session is refused with the command to run.
    let (ok, _, err) = upgrader(&tmp, &["phase", "set", "plan"]);
    assert!(!ok);
    assert!(err.contains("`synthesist session start mine`"), "{err}");
    let started = synth(&tmp)
        .env("USER", "upgrader")
        .args(["session", "start", "mine"])
        .output()
        .unwrap();
    assert!(started.status.success());

    // Straight to EXECUTE is refused with the path; walk it as far as PLAN.
    let (ok, _, err) = upgrader(&tmp, &["phase", "set", "execute"]);
    assert!(!ok);
    assert!(
        err.contains("Legal path: orient -> plan -> agree -> execute"),
        "{err}"
    );
    upgrader_ok(&tmp, &["phase", "set", "plan"]);

    // Claims under a tree and a spec that were never created.
    let (ok, _, err) = upgrader(&tmp, &["task", "add", "ghost/none", "more"]);
    assert!(!ok);
    assert!(
        err.contains("`synthesist tree add ghost --description <text>`"),
        "{err}"
    );
    upgrader_ok(
        &tmp,
        &["tree", "add", "ghost", "--description", "found by check"],
    );
    upgrader_ok(&tmp, &["spec", "add", "ghost/none", "--goal", "g"]);
    upgrader_ok(&tmp, &["spec", "add", "k/nospec", "--goal", "g"]);
    upgrader_ok(&tmp, &["task", "add", "ghost/none", "more"]);

    upgrader_ok(&tmp, &["phase", "set", "agree"]);
    upgrader_ok(&tmp, &["phase", "set", "execute"]);

    // t6 was left in progress by the old session, which is still open.
    let (ok, _, err) = upgrader(&tmp, &["task", "done", "k/s", "t6"]);
    assert!(!ok);
    assert!(
        err.contains("already owned by s1") && err.contains("is still open and last wrote on"),
        "{err}"
    );
    // The human says it is abandoned: release its work, then close it.
    let (ok, _, err) = upgrader(&tmp, &["session", "close", "s1"]);
    assert!(!ok);
    assert!(
        err.contains("`synthesist --force task reset --owned-by s1`"),
        "{err}"
    );
    upgrader_ok(&tmp, &["--force", "task", "reset", "--owned-by", "s1"]);
    upgrader_ok(&tmp, &["session", "close", "s1"]);
    upgrader_ok(&tmp, &["task", "claim", "k/s", "t6"]);
    upgrader_ok(&tmp, &["task", "done", "k/s", "t6"]);

    // t4 is an ordinary pending task; t3, done before it, stays done.
    upgrader_ok(&tmp, &["task", "claim", "k/s", "t4"]);
    upgrader_ok(&tmp, &["task", "done", "k/s", "t4"]);

    // Finished history stays final and says what to do instead.
    let (ok, _, err) = upgrader(&tmp, &["task", "claim", "k/s", "t1"]);
    assert!(!ok);
    assert!(
        err.contains("A done task is final; add a new task instead."),
        "{err}"
    );

    let check = read_json(&tmp, &["check"]);
    assert_eq!(check["passed"], true);
    let blocking: Vec<&serde_json::Value> = check["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["needs_action"] == true)
        .collect();
    assert!(blocking.is_empty(), "{blocking:?}");
    assert!(
        read_json(&tmp, &["status"])
            .get("needs_attention")
            .is_none()
    );
}

/// Two writers each added `t1` to the same spec. `check` says so, the
/// command it prints gives each task its own id, and both are then
/// reachable.
#[test]
fn test_task_id_collision_is_separated() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "mine"]);
    let other = tempfile::tempdir().unwrap();
    let theirs = |args: &[&str]| {
        synth(&other)
            .env("USER", "someone-else")
            .args(["--session", "theirs", "--force"])
            .args(args)
            .assert()
            .success();
    };
    synth(&other).args(["init"]).assert().success();
    synth(&other)
        .env("USER", "someone-else")
        .args(["session", "start", "theirs"])
        .assert()
        .success();
    theirs(&["tree", "add", "elsewhere", "--description", "d"]);
    theirs(&["tree", "add", "k", "--description", "d"]);
    theirs(&["spec", "add", "k/s", "--goal", "g"]);
    theirs(&["task", "add", "k/s", "theirs", "--gate", "human"]);
    // Only their session and their task reach us; the tree and spec
    // heads are collapsed first so this test is about the task alone.
    for entry in std::fs::read_dir(other.path().join("claims")).unwrap() {
        let entry = entry.unwrap();
        if entry.path().join("log.jsonl").is_file() {
            let target = tmp.path().join("claims").join(entry.file_name());
            std::fs::create_dir_all(&target).unwrap();
            std::fs::copy(entry.path().join("log.jsonl"), target.join("log.jsonl")).unwrap();
        }
    }
    let _ = std::fs::remove_file(tmp.path().join("claims/_view.gamma"));

    let warnings = warnings_of(&tmp, "duplicate_head");
    let task_warning = warnings
        .iter()
        .find(|m| m.starts_with("task k/s/t1 has 2 live heads"))
        .unwrap_or_else(|| panic!("{warnings:?}"));
    assert!(
        task_warning.contains("`synthesist task separate k/s t1`"),
        "{task_warning}"
    );

    // It changes the plan, so EXECUTE refuses it and points at REPLAN.
    plan_to_execute(&tmp);
    let err = err_text(&tmp, &["task", "separate", "k/s", "t1"]);
    assert!(
        err.contains("Path from here: execute -> reflect -> replan."),
        "{err}"
    );
    ok_json(&tmp, &["phase", "set", "reflect"]);
    ok_json(&tmp, &["phase", "set", "replan"]);

    assert_eq!(follow_directions(&tmp, "s1", task_warning), 1);
    let tasks = read_json(&tmp, &["task", "list", "k/s"]);
    let mut seen: Vec<(String, String)> = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["id"].as_str().unwrap().to_string(),
                t["summary"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        vec![("t1".into(), "mine".into()), ("t2".into(), "theirs".into())]
    );
    // The moved task kept its properties.
    assert_eq!(show(&tmp, "t2")["gate"], "human");

    let after = warnings_of(&tmp, "duplicate_head");
    assert!(!after.iter().any(|m| m.starts_with("task ")), "{after:?}");
    // The renumbering is not reported as an illegal step.
    assert!(warnings_of(&tmp, "illegal_transition").is_empty());

    let err = err_text(&tmp, &["task", "separate", "k/s", "t1"]);
    assert!(
        err.contains("has one live head") && err.contains("nothing to do"),
        "{err}"
    );
}

// -----------------------------------------------------------------------------
// Findings of the backwards-compatibility test (enforcement t25)
// -----------------------------------------------------------------------------

/// Claiming a task that is already in progress says who holds it and
/// what to do, for each of the three cases.
#[test]
fn test_claim_of_a_held_task_says_who_holds_it() {
    let tmp = estate_with_task_in("in_progress");
    enter(&tmp, "execute");
    let err = err_text(&tmp, &["task", "claim", "k/s", "t1"]);
    assert!(
        err.contains("It is already yours; run `synthesist task done k/s t1`"),
        "{err}"
    );

    synth(&tmp)
        .args(["session", "start", "s2"])
        .assert()
        .success();
    assert!(forced_as(&tmp, "s2", &["phase", "set", "agree"]).0);
    assert!(run_as(&tmp, "s2", &["phase", "set", "execute"]).0);
    let (_, _, err) = run_as(&tmp, "s2", &["task", "claim", "k/s", "t1"]);
    assert!(
        err.contains("It is held by session s1. Session s1 is still open")
            && err.contains("run `synthesist --force task reset k/s t1`, then claim it"),
        "{err}"
    );
}

/// `task acceptance --clear` removes criteria so prose ones can be
/// replaced, and a missing command is explained when `task done` fails.
#[test]
fn test_prose_acceptance_is_explained_and_can_be_cleared() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "work"]);
    ok_json(
        &tmp,
        &[
            "task",
            "acceptance",
            "k/s",
            "t1",
            "--criterion",
            "covered",
            "--verify",
            "zz-no-such-program-zz covers the new path",
        ],
    );
    let warnings = warnings_of(&tmp, "acceptance_not_a_command");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains("`synthesist task show k/s t1`"),
        "{}",
        warnings[0]
    );

    plan_to_execute(&tmp);
    ok_json(&tmp, &["task", "claim", "k/s", "t1"]);
    let err = err_text(&tmp, &["task", "done", "k/s", "t1"]);
    assert!(
        err.contains("exited with status 127")
            && err.contains("the criterion may be a description, not a command")
            && err.contains("`synthesist task acceptance <tree/spec> <id> --clear`"),
        "{err}"
    );

    // Clearing is a plan change: REPLAN, then agree again.
    let err = err_text(&tmp, &["task", "acceptance", "k/s", "t1", "--clear"]);
    assert!(
        err.contains("Path from here: execute -> reflect -> replan."),
        "{err}"
    );
    ok_json(&tmp, &["phase", "set", "reflect"]);
    ok_json(&tmp, &["phase", "set", "replan"]);
    let out = ok_json(&tmp, &["task", "acceptance", "k/s", "t1", "--clear"]);
    assert_eq!(out["cleared"], 1);
    assert!(show(&tmp, "t1").get("acceptance").is_none());
    assert!(warnings_of(&tmp, "acceptance_not_a_command").is_empty());
    let err = err_text(&tmp, &["task", "acceptance", "k/s", "t1", "--clear"]);
    assert!(err.contains("has no acceptance criteria"), "{err}");

    ok_json(&tmp, &["phase", "set", "agree"]);
    ok_json(&tmp, &["phase", "set", "execute"]);
    ok_json(&tmp, &["task", "done", "k/s", "t1"]);
}

/// `session list` shows who started each session, not the caller.
#[test]
fn test_session_list_shows_the_real_asserter() {
    let tmp = estate_in_plan();
    let out = synth(&tmp)
        .env("USER", "someone-else")
        .args(["session", "list"])
        .output()
        .unwrap();
    let list: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let asserter = list["sessions"][0]["asserter_base"].as_str().unwrap();
    assert!(asserter.ends_with(":s1"), "{asserter}");
    assert!(!asserter.contains("someone-else"), "{asserter}");
}

/// An open task whose dependency was cancelled is reported, and the
/// printed command makes it claimable.
#[test]
fn test_cancelled_dependency_is_reported_and_fixed_by_the_printed_command() {
    let tmp = estate_in_plan();
    ok_json(&tmp, &["task", "add", "k/s", "first"]);
    ok_json(
        &tmp,
        &["task", "add", "k/s", "second", "--depends-on", "t1"],
    );
    ok_json(&tmp, &["task", "cancel", "k/s", "t1"]);
    let warnings = warnings_of(&tmp, "cancelled_dependency");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let status = read_json(&tmp, &["status"]);
    assert_eq!(status["needs_attention"][0]["kind"], "cancelled_dependency");

    assert_eq!(
        follow_directions(&tmp, "s1", &warnings[0]),
        1,
        "{}",
        warnings[0]
    );
    assert!(warnings_of(&tmp, "cancelled_dependency").is_empty());
    plan_to_execute(&tmp);
    ok_json(&tmp, &["task", "claim", "k/s", "t2"]);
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

    /// A DOT selection too large to read warns on stderr and is still
    /// written in full, so a pipe into another tool keeps working.
    #[test]
    fn format_dot_warns_about_very_large_selections() {
        let tmp = tempfile::tempdir().unwrap();
        let mut docs = vec![tree("a1", "p")];
        for i in 0..501 {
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
        graph_cmd(tmp.path(), &["--format", "dot"])
            .assert()
            .success()
            .stdout(predicate::str::contains("\"task:p/s/t500\""))
            .stdout(predicate::str::contains("warning").not())
            .stderr(predicate::str::contains("501 task nodes"))
            .stderr(predicate::str::contains("--spec"));
        graph_cmd(
            tmp.path(),
            &[
                "--format",
                "dot",
                "--search",
                "t50",
                "--search-mode",
                "filter",
            ],
        )
        .assert()
        .success()
        .stderr(predicate::str::contains("task nodes").not());
    }

    /// `--search` shows its matches as text in dot and mermaid, not by
    /// colour. Filter mode marks nothing: the selection is the answer.
    #[test]
    fn search_matches_are_marked_in_dot_and_mermaid() {
        let tmp = tempfile::tempdir().unwrap();
        standard(tmp.path());
        for format in ["dot", "mermaid"] {
            let run =
                |extra: &[&str]| graph_out(tmp.path(), &[&["--format", format], extra].concat());
            assert!(!run(&[]).contains('★'), "{format}: no search, no mark");
            assert!(!run(&["--search", "zzz"]).contains('★'), "{format}");

            // Only t3's description says OAuth.
            let out = run(&["--search", "oauth"]);
            let marked: Vec<&str> = out.lines().filter(|l| l.contains('★')).collect();
            assert_eq!(marked.len(), 1, "{format}: {marked:?}");
            assert!(marked[0].contains("★ match") && marked[0].contains("description"));
            assert!(marked[0].contains("t3"), "{format}: {marked:?}");

            // Groups are marked too.
            let spec = run(&["--search", "old"]);
            assert!(
                spec.lines()
                    .any(|l| l.contains("spec old") && l.contains('★')),
                "{format}: {spec}"
            );

            let filtered = run(&["--search", "oauth", "--search-mode", "filter"]);
            assert!(
                filtered.contains("t3") && !filtered.contains('★'),
                "{format}"
            );
        }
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
        // `task update` is a plan change: accepted in PLAN and REPLAN only.
        s(&[
            "task",
            "update",
            "web/billing",
            "t2",
            "--summary",
            "renamed",
        ]);
        s(&["phase", "set", "agree"]);
        s(&["phase", "set", "execute"]);
        s(&["task", "wait", "web/billing", "t1", "--reason", "vendor"]);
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

    // ---------------------------------------------------------------
    // The text formats, drawn by the real tools. Each test skips when
    // its tool cannot run here, unless REQUIRE_RENDERERS is set, as it
    // is in CI.
    // ---------------------------------------------------------------

    /// Can this command run and succeed? Being on PATH is not enough: a
    /// version-manager shim exists for a tool it then refuses to run.
    fn runs(cmd: &mut std::process::Command) -> bool {
        cmd.output().is_ok_and(|out| out.status.success())
    }

    /// Report a drawing test as skipped, or fail it when the renderers
    /// are required.
    fn skip_drawing(tool: &str) {
        assert!(
            std::env::var_os("REQUIRE_RENDERERS").is_none(),
            "REQUIRE_RENDERERS is set, but {tool} does not run here"
        );
        eprintln!("skipping: {tool} does not run here");
    }

    /// Text that Graphviz or Mermaid interprets unless it is escaped.
    /// Each fits on one label line.
    const INTERPRETED: [&str; 18] = [
        "set direction TB now",
        "$$x^2$$ and $$y$$",
        "fa:fa-car drive",
        "C:\\new\\Name \\G \\l",
        "ends with backslash \\",
        "run `make build` now",
        "see https://example.com/x",
        "mail me@example.com",
        "[a](b) link",
        "1. first item",
        "- dash item",
        "# heading",
        "**bold** ~~gone~~",
        "style a: b:(c)",
        "50%% done; a --> b",
        "&lt;b&gt; &amp; #35;",
        "<b>x</b> {y} |z| \"q\"",
        "<script>alert(1)</script>",
    ];

    /// Per [`INTERPRETED`] text a tree, a spec and a task carrying it as
    /// name, id and summary, and a spec of dirty data: a cycle, a missing
    /// dependency, conflicting heads, unknown statuses, next to two specs
    /// without tasks.
    fn renderer_estate(dir: &Path) {
        let mut docs = vec![
            tree("a1", "p"),
            spec("b1", "p", "dirty", "active"),
            spec("b2", "p", "bare", "active"),
            spec("b3", "p", "bare2", "draft"),
            task("d1", "p", "dirty", "c1", "pending", &["c2"]),
            task("d2", "p", "dirty", "c2", "pending", &["c1"]),
            task("d3", "p", "dirty", "lost", "pending", &["nope"]),
            task("d4", "p", "dirty", "two", "done", &[]),
            task("d5", "p", "dirty", "two", "blocked", &[]),
            task("d6", "p", "dirty", "odd", "end", &["two"]),
            task("d7", "p", "dirty", "none", "", &["two"]),
        ];
        for (i, text) in INTERPRETED.iter().enumerate() {
            let tid = format!("t{i}");
            let mut t = task(&tid, text, text, &tid, "pending", &[]);
            t["synthesist:summary"] = json!(text);
            docs.extend([
                tree(&format!("tr{i}"), text),
                spec(&format!("sp{i}"), text, text, "active"),
                t,
            ]);
        }
        write_log(dir, "user-local-test", &docs);
    }

    /// The text of an SVG with tags, white space and word joiners
    /// removed, character references decoded, and Mermaid's lookalikes
    /// mapped back.
    fn svg_text(svg: &str) -> String {
        let mut text = String::new();
        for part in svg.split('<') {
            text.push_str(part.split_once('>').map_or(part, |(_, t)| t));
        }
        let mut out = String::new();
        let mut rest = text.as_str();
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            rest = &rest[i + 1..];
            let Some((name, tail)) = rest.split_once(';') else {
                break;
            };
            rest = tail;
            out.push(match name {
                "lt" => '<',
                "gt" => '>',
                "amp" => '&',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                n => {
                    let n = n.trim_start_matches('#');
                    n.strip_prefix('x')
                        .map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok())
                        .and_then(char::from_u32)
                        .unwrap_or_else(|| panic!("character reference &{name};"))
                }
            });
        }
        out.push_str(rest);
        out.chars()
            .filter(|c| !c.is_whitespace() && *c != '\u{2060}')
            .map(|c| match c {
                '\u{02cb}' => '`',
                '\u{223c}' => '~',
                '\u{2217}' => '*',
                c => c,
            })
            .collect()
    }

    /// Render [`renderer_estate`] in `format`, draw it with `draw` (which
    /// reads `in` and writes `out.svg` in its working directory), and
    /// check that every text survived as text in all three places. The
    /// words next to it in the label tell them apart.
    fn draw_and_check(format: &str, draw: &mut std::process::Command) -> (String, String) {
        let tmp = tempfile::tempdir().unwrap();
        renderer_estate(tmp.path());
        let src = graph_out(tmp.path(), &["--format", format]);
        std::fs::write(tmp.path().join("in"), &src).unwrap();
        let out = draw.current_dir(tmp.path()).output().unwrap();
        assert!(
            out.status.success(),
            "{format}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let svg = std::fs::read_to_string(tmp.path().join("out.svg")).unwrap();
        assert!(!svg.contains("<script"), "{format}: text became markup");
        let text = svg_text(&svg);
        for (i, name) in INTERPRETED.iter().enumerate() {
            let name: String = name.chars().filter(|c| !c.is_whitespace()).collect();
            for want in [
                format!("tree{name}"),
                format!("spec{name}"),
                format!("{name}○t{i}·pending"),
            ] {
                assert!(text.contains(&want), "{format}: `{want}` was not drawn");
            }
        }
        (src, svg)
    }

    #[test]
    fn graphviz_draws_the_dot_output() {
        if !runs(std::process::Command::new("dot").arg("-V")) {
            return skip_drawing("dot");
        }
        let (src, svg) = draw_and_check(
            "dot",
            std::process::Command::new("dot").args(["-Tsvg", "-o", "out.svg", "in"]),
        );
        assert_eq!(
            svg.matches("class=\"edge\"").count(),
            src.matches(" -> ").count()
        );
        // 3 specs, 6 dirty tasks, 1 ghost, and a spec and a task per text.
        assert_eq!(
            svg.matches("class=\"node\"").count(),
            3 + 6 + 1 + 2 * INTERPRETED.len()
        );
    }

    #[test]
    fn mermaid_draws_the_mermaid_output() {
        let mmdc = || {
            let mut cmd = std::process::Command::new("mmdc");
            cmd.args(["-i", "in", "-o", "out.svg"]);
            cmd
        };
        // mmdc needs a browser it can start, so probe with a drawing.
        let probe = tempfile::tempdir().unwrap();
        std::fs::write(probe.path().join("in"), "flowchart LR\n  a --> b\n").unwrap();
        if !runs(mmdc().current_dir(probe.path())) || !probe.path().join("out.svg").is_file() {
            return skip_drawing("mmdc");
        }
        let (_, svg) = draw_and_check("mermaid", &mut mmdc());
        assert!(!svg.contains("Unsupported markdown"));
        // Without a node inside, the titles of both specs overlap.
        assert_eq!(svg_text(&svg).matches("(notasksselected)").count(), 2);
    }

    /// The pure helpers of graph.js (closed class tables, hash encoding,
    /// search highlighting) under node, when node is installed.
    #[test]
    fn graph_js_pure_helpers() {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/graph_js/pure_helpers.test.js");
        if !runs(std::process::Command::new("node").arg("--version")) {
            eprintln!("skipping graph_js_pure_helpers: node does not run here");
            return;
        }
        let out = std::process::Command::new("node")
            .arg(&script)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
