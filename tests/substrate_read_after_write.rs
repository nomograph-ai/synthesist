//! Read-after-write cost: how long the first read takes after one
//! write, compared with a warm read.
//!
//! Every write moves the heads signal; the next read indexes only the
//! appended line (an update of the shared index, not a rebuild). The
//! test measures, on the estate named by `SUBSTRATE_ESTATE`:
//!
//! - `cold_ms`: first `status` on a fresh estate (index absent)
//! - `warm_ms`: median `status` with nothing changed
//! - `write_ms`: median `discovery add` (one claim)
//! - `first_read_ms`: median first `status` after that write
//!
//! over `SUBSTRATE_REPS` (default 3) write/read pairs, and prints one
//! `SUBSTRATE_RESULT` line.
//!
//! Run: `SUBSTRATE_ESTATE=large cargo test --release
//!       --test substrate_read_after_write -- --nocapture`
//!
//! The update's cost is mostly `fsync`s; set `TMPDIR` to a directory
//! on the filesystem you care about (the default is often tmpfs, where
//! an fsync is free).

mod substrate;

use serde_json::{Value, json};
use substrate::harness::{self, Estate};

fn measure() -> Value {
    let reps = harness::env_usize("SUBSTRATE_REPS", 3);
    let e = Estate::from_env();
    let slot = e
        .manifest
        .storm
        .last()
        .expect("estate has a storm slot")
        .clone();
    let ts = format!("{}/{}", slot.tree, slot.spec);
    let ok = |r: harness::CmdResult| {
        assert!(r.ok, "{} failed: {}", r.kind, r.stderr);
        r.ms
    };

    let cold = ok(e.run(None, &["status"]));
    let mut warm = Vec::new();
    let mut write = Vec::new();
    let mut first = Vec::new();
    for i in 0..reps {
        warm.push(ok(e.run(None, &["status"])));
        let finding = format!("read-after-write probe {i}");
        write.push(ok(e.run(
            Some(&slot.session),
            &["discovery", "add", &ts, "--finding", &finding],
        )));
        first.push(ok(e.run(None, &["status"])));
    }
    let v = json!({
        "estate": e.params.name,
        "profile": harness::profile(),
        "claims": e.manifest.total_claims,
        "reps": reps,
        "cold_ms": harness::r1(cold),
        "warm_ms": harness::r1(harness::pct(&warm, 50.0)),
        "write_ms": harness::r1(harness::pct(&write, 50.0)),
        "first_read_ms": harness::r1(harness::pct(&first, 50.0)),
        "first_read_max_ms": harness::r1(harness::pct(&first, 100.0)),
    });
    harness::emit("read_after_write", v.clone());
    v
}

/// Measurement only: prints the numbers, asserts a generous bound.
#[test]
fn read_after_write_is_measured() {
    let v = measure();
    let first = v["first_read_ms"].as_f64().unwrap();
    assert!(first < 120_000.0, "first read after write took {first} ms");
}

/// A one-claim write does not make the next read pay for re-indexing
/// the whole estate.
#[test]
fn first_read_after_write_costs_about_a_warm_read() {
    let v = measure();
    let warm = v["warm_ms"].as_f64().unwrap();
    let first = v["first_read_ms"].as_f64().unwrap();
    let bound = 1.5 * warm + 10.0;
    assert!(
        first <= bound,
        "first read after a one-claim write took {first} ms; warm read {warm} ms; \
         bound {bound} ms (was the whole index rebuilt?)"
    );
}
