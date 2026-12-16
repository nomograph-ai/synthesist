//! Integration tests for `synthesist/src/migrations/`.
//!
//! Covers:
//! - `V2ToV3::detect` on a v2 layout returns true.
//! - `V2ToV3::detect` on an empty dir returns false.
//! - `V2ToV3::detect` on a v3 layout (has log.jsonl) returns false.
//! - `apply_chain` writes `claims/_schema.json` with correct version.
//! - End-to-end v2->v3: builds a v2 fixture, runs V2ToV3.run, checks log lines.
//! - Tarball backup is written.
//! - `--dry-run` skips schema.json and log writes.
//! - `--no-backup` skips the tarball.
//! - Lattice-typed claim errors with UnsupportedClaimType.
//! - `migrate list` JSON output contains v2-to-v3 entry.
//! - `migrate status` on fresh store says "fresh store".
//! - `migrate v2-to-v3` routes to same code as `migrate run --target 3.0.0`.

#![allow(deprecated)]

use std::path::Path;

use assert_cmd::prelude::*;
use nomograph_claim::claim::{Claim, ClaimType};
use nomograph_claim::store::Store as V2Store;
use nomograph_synthesist::migrations::{
    Migration, MigrationError, MigrationOpts, registry, runner, schema, v2_to_v3::V2ToV3,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use time::OffsetDateTime;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

/// Build a minimal v2 claim fixture in `claims/` inside `dir`.
///
/// Returns the claims dir path.
fn make_v2_store(dir: &Path) -> std::path::PathBuf {
    let claims = dir.join("claims");
    let mut store = V2Store::init(&claims).expect("init v2 store");
    let now = OffsetDateTime::now_utc();

    let task_claim = Claim {
        id: Claim::compute_id(
            &ClaimType::Task,
            &json!({"summary": "test task", "status": "pending"}),
            now,
            "user:local:test",
            now,
        ),
        claim_type: ClaimType::Task,
        props: json!({"summary": "test task", "status": "pending"}),
        valid_from: now,
        valid_until: None,
        supersedes: None,
        parent_asserter: None,
        asserted_by: "user:local:test".to_string(),
        asserted_at: now,
    };
    store.append(&task_claim).expect("append task claim");

    let spec_claim = Claim {
        id: Claim::compute_id(
            &ClaimType::Spec,
            &json!({"tree": "t1", "id": "s1", "goal": "goal", "status": "active", "topics": ["foo"], "agree_snapshot": []}),
            now,
            "user:local:test",
            now,
        ),
        claim_type: ClaimType::Spec,
        props: json!({"tree": "t1", "id": "s1", "goal": "goal", "status": "active", "topics": ["foo"], "agree_snapshot": []}),
        valid_from: now,
        valid_until: None,
        supersedes: None,
        parent_asserter: None,
        asserted_by: "user:local:test".to_string(),
        asserted_at: now,
    };
    store.append(&spec_claim).expect("append spec claim");

    claims
}

// ---------------------------------------------------------------------------
// detect() tests
// ---------------------------------------------------------------------------

#[test]
fn detect_returns_true_on_v2_layout() {
    let dir = TempDir::new().unwrap();
    make_v2_store(dir.path());
    let v2 = V2ToV3;
    assert!(v2.detect(dir.path()).unwrap(), "should detect v2 layout");
}

#[test]
fn detect_returns_false_on_empty_dir() {
    let dir = TempDir::new().unwrap();
    let v2 = V2ToV3;
    assert!(
        !v2.detect(dir.path()).unwrap(),
        "should not detect in empty dir"
    );
}

#[test]
fn detect_returns_false_on_v3_layout() {
    let dir = TempDir::new().unwrap();
    // Create a v3 layout: claims/<asserter>/log.jsonl exists.
    let asserter_dir = dir.path().join("claims").join("user:local:test");
    std::fs::create_dir_all(&asserter_dir).unwrap();
    std::fs::write(asserter_dir.join("log.jsonl"), b"{}").unwrap();
    // Also create claims/changes/ so the v2 heuristic would fire if not for the log.
    std::fs::create_dir_all(dir.path().join("claims").join("changes")).unwrap();

    let v2 = V2ToV3;
    assert!(
        !v2.detect(dir.path()).unwrap(),
        "should not detect when log.jsonl present"
    );
}

// ---------------------------------------------------------------------------
// End-to-end v2 -> v3 run
// ---------------------------------------------------------------------------

#[test]
fn end_to_end_v2_to_v3_produces_log_lines() {
    let dir = TempDir::new().unwrap();
    make_v2_store(dir.path());

    let v2 = V2ToV3;
    let opts = MigrationOpts {
        dry_run: false,
        backup: false, // skip tarball for speed; tested separately
    };
    let report = v2.run(dir.path(), &opts).unwrap();

    assert_eq!(report.artifacts_touched, 2, "should translate 2 claims");

    // Check that log.jsonl was written for the asserter.
    // LogWriter maps colons to hyphens in asserter dir names.
    let log_path = dir
        .path()
        .join("claims")
        .join("user-local-test")
        .join("log.jsonl");
    assert!(log_path.exists(), "log.jsonl should exist");

    let content = std::fs::read_to_string(&log_path).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 2, "should have 2 log lines");

    // Spot-check one line: it should be valid JSON with synthesist: namespace.
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert!(
        first["@id"]
            .as_str()
            .unwrap()
            .starts_with("synthesist:claim/"),
        "id should use synthesist: prefix, got: {}",
        first["@id"]
    );
}

// ---------------------------------------------------------------------------
// apply_chain writes _schema.json
// ---------------------------------------------------------------------------

#[test]
fn apply_chain_writes_schema_json() {
    let dir = TempDir::new().unwrap();
    make_v2_store(dir.path());

    let chain = runner::plan(dir.path(), None).unwrap();
    let opts = MigrationOpts {
        dry_run: false,
        backup: false,
    };
    runner::apply_chain(dir.path(), &chain, &opts).unwrap();

    let schema_path = dir.path().join("claims").join("_schema.json");
    assert!(schema_path.exists(), "_schema.json should be written");

    let record = schema::read(&dir.path().join("claims")).unwrap().unwrap();
    assert_eq!(record.schema_version, "3.0.0");
    assert!(!record.migrated_at.is_empty());
}

// ---------------------------------------------------------------------------
// Tarball backup
// ---------------------------------------------------------------------------

#[test]
fn tarball_backup_is_written() {
    let dir = TempDir::new().unwrap();
    make_v2_store(dir.path());

    let v2 = V2ToV3;
    let opts = MigrationOpts {
        dry_run: false,
        backup: true,
    };
    let report = v2.run(dir.path(), &opts).unwrap();

    assert!(report.backup_path.is_some(), "backup_path should be set");
    let bp = report.backup_path.unwrap();
    assert!(bp.exists(), "tarball should exist at {}", bp.display());
    assert!(
        bp.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with(".tar.gz"),
        "backup should be .tar.gz"
    );
}

// ---------------------------------------------------------------------------
// --no-backup skips tarball
// ---------------------------------------------------------------------------

#[test]
fn no_backup_skips_tarball() {
    let dir = TempDir::new().unwrap();
    make_v2_store(dir.path());

    let v2 = V2ToV3;
    let opts = MigrationOpts {
        dry_run: false,
        backup: false,
    };
    let report = v2.run(dir.path(), &opts).unwrap();

    assert!(
        report.backup_path.is_none(),
        "backup_path should be None with no_backup"
    );
    let archive = dir.path().join(".synthesist-v2-backup.tar.gz");
    assert!(
        !archive.exists(),
        "tarball should not be written with no_backup"
    );
}

// ---------------------------------------------------------------------------
// dry-run: no schema.json, no log written
// ---------------------------------------------------------------------------

#[test]
fn dry_run_skips_schema_json_and_log_writes() {
    let dir = TempDir::new().unwrap();
    make_v2_store(dir.path());

    let chain = runner::plan(dir.path(), None).unwrap();
    let opts = MigrationOpts {
        dry_run: true,
        backup: false,
    };
    let reports = runner::apply_chain(dir.path(), &chain, &opts).unwrap();
    assert_eq!(reports.len(), 1);

    // Schema file should NOT exist.
    let schema_path = dir.path().join("claims").join("_schema.json");
    assert!(
        !schema_path.exists(),
        "_schema.json should not be written in dry-run"
    );

    // Log file should NOT exist.
    let log_path = dir
        .path()
        .join("claims")
        .join("user:local:test")
        .join("log.jsonl");
    assert!(
        !log_path.exists(),
        "log.jsonl should not be written in dry-run"
    );
}

// ---------------------------------------------------------------------------
// UnsupportedClaimType for lattice-typed claims
// ---------------------------------------------------------------------------

#[test]
fn unsupported_claim_type_error_for_lattice_types() {
    use nomograph_synthesist::migrations::v2_to_v3::module_for_type;
    for ty in [
        ClaimType::Stakeholder,
        ClaimType::Topic,
        ClaimType::Signal,
        ClaimType::Disposition,
        ClaimType::Intent,
        ClaimType::Heartbeat,
        ClaimType::Directive,
    ] {
        let result = module_for_type(&ty);
        assert!(
            matches!(result, Err(MigrationError::UnsupportedClaimType { .. })),
            "expected UnsupportedClaimType for {}",
            ty.as_str()
        );
    }
}

/// The CLI with the estate overrides cleared: `migrate` honours
/// `SYNTHESIST_DIR`, so a value inherited from the developer's shell
/// would point these tests at a real estate.
fn synth_cli() -> std::process::Command {
    let mut cmd = std::process::Command::cargo_bin("synthesist").unwrap();
    cmd.env("SYNTHESIST_OFFLINE", "1")
        .env_remove("SYNTHESIST_DIR")
        .env_remove("SYNTHESIST_SESSION")
        .env_remove("SYNTHESIST_MANIFEST");
    cmd
}

/// Every file under `dir` with its bytes, sorted by path.
fn tree_bytes(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                walk(base, &p, out);
            } else {
                let rel = p.strip_prefix(base).unwrap().display().to_string();
                out.push((rel, std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn stdout_json(output: &std::process::Output) -> Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("output should be JSON")
}

// ---------------------------------------------------------------------------
// `migrate list` CLI output
// ---------------------------------------------------------------------------

#[test]
fn migrate_list_json_contains_v2_to_v3() {
    let mut cmd = synth_cli();
    cmd.args(["migrate", "list"]);
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "migrate list should succeed");

    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    let v: Value = serde_json::from_str(stdout).expect("output should be JSON");

    let migrations = v["migrations"].as_array().unwrap();
    assert!(!migrations.is_empty(), "should have at least one migration");

    let first = &migrations[0];
    assert_eq!(first["from_version"], "2.x");
    assert_eq!(first["to_version"], "3.0.0");
}

// ---------------------------------------------------------------------------
// `migrate status` on a fresh store
// ---------------------------------------------------------------------------

#[test]
fn migrate_status_on_fresh_store_says_fresh() {
    let dir = TempDir::new().unwrap();
    let mut cmd = synth_cli();
    cmd.args(["migrate", "status"]).current_dir(dir.path());
    let output = cmd.output().unwrap();
    assert!(output.status.success(), "migrate status should succeed");

    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    let v: Value = serde_json::from_str(stdout).expect("output should be JSON");

    let status = v["status"].as_str().unwrap_or("");
    assert!(
        status.contains("fresh") || status.contains("latest"),
        "fresh store should report fresh/latest, got: {status}"
    );
}

// ---------------------------------------------------------------------------
// `migrate v2-to-v3` routes to same code as `migrate run --target 3.0.0`
// ---------------------------------------------------------------------------

#[test]
fn migrate_v2_to_v3_equivalent_to_run_with_target() {
    // Both should produce the same schema_version in _schema.json.
    // We test by running v2-to-v3 on one fixture and checking the result.
    let dir = TempDir::new().unwrap();
    make_v2_store(dir.path());

    let mut cmd = synth_cli();
    cmd.args(["migrate", "v2-to-v3"]).current_dir(dir.path());
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "migrate v2-to-v3 should succeed; stderr: {}",
        std::str::from_utf8(&output.stderr).unwrap()
    );

    let record = schema::read(&dir.path().join("claims")).unwrap().unwrap();
    assert_eq!(record.schema_version, "3.0.0");

    // Now build a second fixture and run via `migrate run --target`.
    let dir2 = TempDir::new().unwrap();
    make_v2_store(dir2.path());

    let mut cmd2 = synth_cli();
    cmd2.args(["migrate", "run", "--target", "3.0.0"])
        .current_dir(dir2.path());
    let output2 = cmd2.output().unwrap();
    assert!(
        output2.status.success(),
        "migrate run --target should succeed; stderr: {}",
        std::str::from_utf8(&output2.stderr).unwrap()
    );

    let record2 = schema::read(&dir2.path().join("claims")).unwrap().unwrap();
    assert_eq!(record2.schema_version, "3.0.0");
}

// ---------------------------------------------------------------------------
// registry() content
// ---------------------------------------------------------------------------

#[test]
fn registry_contains_v2_to_v3() {
    let reg = registry();
    assert_eq!(reg.len(), 1, "registry should have exactly 1 migration");
    assert_eq!(reg[0].source_version(), "2.x");
    assert_eq!(reg[0].to_version(), "3.0.0");
}

// ---------------------------------------------------------------------------
// `migrate` works on the estate every other command would use
// ---------------------------------------------------------------------------

/// `--data-dir` names the estate; the current directory is not looked at
/// and nothing is created in it.
#[test]
fn migrate_status_honours_data_dir() {
    let estate = TempDir::new().unwrap();
    make_v2_store(estate.path());
    let elsewhere = TempDir::new().unwrap();

    let out = synth_cli()
        .current_dir(elsewhere.path())
        .args(["--data-dir", estate.path().to_str().unwrap()])
        .args(["migrate", "status"])
        .output()
        .unwrap();
    let v = stdout_json(&out);
    assert_eq!(v["status"], "migrations pending", "{v}");
    assert_eq!(v["pending"][0]["to_version"], "3.0.0", "{v}");
    assert!(tree_bytes(elsewhere.path()).is_empty(), "cwd left alone");
}

#[test]
fn migrate_status_honours_synthesist_dir_env() {
    let estate = TempDir::new().unwrap();
    make_v2_store(estate.path());
    let elsewhere = TempDir::new().unwrap();

    let out = synth_cli()
        .current_dir(elsewhere.path())
        .env("SYNTHESIST_DIR", estate.path())
        .args(["migrate", "status"])
        .output()
        .unwrap();
    let v = stdout_json(&out);
    assert_eq!(v["status"], "migrations pending", "{v}");
    assert!(tree_bytes(elsewhere.path()).is_empty(), "cwd left alone");
}

/// The hazard: a migration aimed at one estate with `--data-dir` must not
/// run against the estate the shell happens to be standing in.
#[test]
fn migrate_run_with_data_dir_migrates_that_estate_and_not_the_cwd() {
    let target = TempDir::new().unwrap();
    make_v2_store(target.path());
    let standing_in = TempDir::new().unwrap();
    make_v2_store(standing_in.path());
    let before = tree_bytes(standing_in.path());

    let out = synth_cli()
        .current_dir(standing_in.path())
        .args(["--data-dir", target.path().to_str().unwrap()])
        .args(["migrate", "run", "--no-backup"])
        .output()
        .unwrap();
    stdout_json(&out);

    let record = schema::read(&target.path().join("claims"))
        .unwrap()
        .expect("the named estate was migrated");
    assert_eq!(record.schema_version, "3.0.0");
    assert_eq!(
        tree_bytes(standing_in.path()),
        before,
        "the estate in the cwd is untouched"
    );
    assert!(
        schema::read(&standing_in.path().join("claims"))
            .unwrap()
            .is_none()
    );
}

/// A dry run against `--data-dir` reads the named estate and writes
/// nothing, there or in the cwd.
#[test]
fn migrate_dry_run_with_data_dir_writes_nothing() {
    let estate = TempDir::new().unwrap();
    make_v2_store(estate.path());
    let before = tree_bytes(estate.path());
    let elsewhere = TempDir::new().unwrap();

    let out = synth_cli()
        .current_dir(elsewhere.path())
        .args(["--data-dir", estate.path().to_str().unwrap()])
        .args(["migrate", "run", "--dry-run"])
        .output()
        .unwrap();
    let v = stdout_json(&out);
    assert!(v.to_string().contains("3.0.0"), "reports the chain: {v}");
    assert_eq!(tree_bytes(estate.path()), before, "dry run wrote nothing");
    assert!(tree_bytes(elsewhere.path()).is_empty(), "cwd left alone");
}

/// With no override, the estate is the nearest `claims/` at or above the
/// cwd, as for every other command.
#[test]
fn migrate_status_finds_the_estate_from_a_subdirectory() {
    let estate = TempDir::new().unwrap();
    make_v2_store(estate.path());
    let sub = estate.path().join("src").join("deep");
    std::fs::create_dir_all(&sub).unwrap();

    let out = synth_cli()
        .current_dir(&sub)
        .args(["migrate", "status"])
        .output()
        .unwrap();
    let v = stdout_json(&out);
    assert_eq!(v["status"], "migrations pending", "{v}");
    assert!(!sub.join("claims").exists(), "nothing created in the cwd");
}

#[test]
fn migrate_with_a_missing_data_dir_fails() {
    let cwd = TempDir::new().unwrap();
    make_v2_store(cwd.path());
    let before = tree_bytes(cwd.path());

    let out = synth_cli()
        .current_dir(cwd.path())
        .args(["--data-dir", "/tmp/definitely-does-not-exist-xyz-123"])
        .args(["migrate", "run"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("does not exist"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(tree_bytes(cwd.path()), before, "cwd estate not migrated");
}

/// A named directory that exists but holds no estate is an error, as for
/// every other command. Naming the `claims/` directory itself is the easy
/// way to get there; it used to report a fresh store.
#[test]
fn migrate_with_a_named_directory_without_an_estate_fails() {
    let estate = TempDir::new().unwrap();
    make_v2_store(estate.path());
    let before = tree_bytes(estate.path());
    let claims = estate.path().join("claims");

    for args in [
        &["migrate", "status"][..],
        &["migrate", "run"],
        &["migrate", "run", "--dry-run"],
        &["migrate", "v2-to-v3"],
    ] {
        for by_flag in [true, false] {
            let mut cmd = synth_cli();
            cmd.current_dir(estate.path());
            if by_flag {
                cmd.arg("--data-dir").arg(&claims);
            } else {
                cmd.env("SYNTHESIST_DIR", &claims);
            }
            let out = cmd.args(args).output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{args:?} should fail");
            assert!(
                err.contains("no `claims/` directory is present there"),
                "{args:?}: {err}"
            );
            assert!(out.stdout.is_empty(), "{args:?} printed a result");
            assert_eq!(tree_bytes(estate.path()), before, "{args:?} wrote");
        }
    }
}

/// A v1 store has no `claims/`. Its error tells the user to run `migrate
/// status`, so naming one explicitly must answer as it does from inside
/// the directory, not advise `init`.
#[test]
fn migrate_status_on_a_named_v1_store_answers_as_from_inside_it() {
    let v1 = TempDir::new().unwrap();
    std::fs::create_dir_all(v1.path().join(".synth")).unwrap();
    std::fs::write(v1.path().join(".synth/main.db"), b"fake").unwrap();
    let before = tree_bytes(v1.path());
    let elsewhere = TempDir::new().unwrap();

    let inside = synth_cli()
        .current_dir(v1.path())
        .args(["migrate", "status"])
        .output()
        .unwrap();
    let named = synth_cli()
        .current_dir(elsewhere.path())
        .arg("--data-dir")
        .arg(v1.path())
        .args(["migrate", "status"])
        .output()
        .unwrap();
    assert_eq!(stdout_json(&named), stdout_json(&inside));
    assert_eq!(tree_bytes(v1.path()), before);
    assert!(!v1.path().join("claims").exists());
}
