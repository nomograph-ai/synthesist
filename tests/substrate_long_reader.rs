//! Long-lived reader: one process holds the index open for reading
//! while other processes run ordinary commands.
//!
//! The holder is this test binary re-executed in child mode
//! (`SUBSTRATE_HOLD_DIR` set): it opens the index with the substrate's
//! own `Gamma::open`, as any synthesist read does, signals ready, and
//! keeps it open until told to stop (at most 60 s). While it holds the
//! index the parent runs reads and writes through the CLI.
//!
//! Desired end state: every command succeeds while a reader is open.
//! Today every command fails with "Database already open" because the
//! index open takes an exclusive lock.
//!
//! Run: `cargo test --release --test substrate_long_reader --
//!       --ignored --nocapture`

mod substrate;

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::json;
use substrate::harness::{self, Estate};

const HOLD_ENV: &str = "SUBSTRATE_HOLD_DIR";

/// Child-mode entry point. A no-op unless `SUBSTRATE_HOLD_DIR` is set.
#[test]
fn child_hold_index_open() {
    let Ok(dir) = std::env::var(HOLD_ENV) else {
        return;
    };
    let claims = Path::new(&dir).join("claims");
    let g = nomograph_claim::gamma::Gamma::open(&claims.join("_view.gamma"), &claims)
        .expect("holder: open gamma index");
    std::fs::write(Path::new(&dir).join("hold.ready"), b"").unwrap();
    let t = Instant::now();
    while !Path::new(&dir).join("hold.stop").exists() && t.elapsed() < Duration::from_secs(60) {
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(g);
}

fn spawn_holder(dir: &Path) -> Child {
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
    child
}

#[test]
#[ignore = "substrate t6: wait for the index instead of failing; allow many readers"]
fn commands_succeed_while_a_reader_holds_the_index() {
    let e = Estate::from_env();
    let slot = e.manifest.storm[0].clone();
    let ts = format!("{}/{}", slot.tree, slot.spec);
    assert!(e.run(None, &["status"]).ok, "warm-up status failed");

    let mut holder = spawn_holder(e.path());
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
    std::fs::write(e.path().join("hold.stop"), b"").unwrap();
    holder.wait().unwrap();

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
