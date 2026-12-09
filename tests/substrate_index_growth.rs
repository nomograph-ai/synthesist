//! Index size after K write+read cycles.
//!
//! Each cycle appends one claim (`discovery add`) and then reads
//! (`status`), which updates the index (in place on large estates, on
//! a copy on small ones; see `gamma_shared`). Records the size of
//! `claims/_view2.gamma` after the first build and after every cycle
//! and prints one `SUBSTRATE_RESULT` line. `SUBSTRATE_CYCLES` sets K
//! (default 10; the default-run measurement uses at most 4 so
//! `make test` stays fast).
//!
//! Run: `SUBSTRATE_CYCLES=10 cargo test --release --test
//!       substrate_index_growth -- --include-ignored --nocapture`

mod substrate;

use serde_json::{Value, json};
use substrate::harness::{self, Estate};

fn measure(cycles: usize) -> Value {
    let e = Estate::from_env();
    let slot = e
        .manifest
        .storm
        .last()
        .expect("estate has a storm slot")
        .clone();
    let ts = format!("{}/{}", slot.tree, slot.spec);
    let ok = |r: harness::CmdResult| assert!(r.ok, "{} failed: {}", r.kind, r.stderr);

    ok(e.run(None, &["status"]));
    let first = e.index_bytes();
    let mut sizes = vec![first];
    for i in 0..cycles {
        let finding = format!("index growth probe {i}");
        ok(e.run(
            Some(&slot.session),
            &["discovery", "add", &ts, "--finding", &finding],
        ));
        ok(e.run(None, &["status"]));
        sizes.push(e.index_bytes());
    }
    let last = *sizes.last().unwrap();
    let v = json!({
        "estate": e.params.name,
        "profile": harness::profile(),
        "cycles": cycles,
        "log_bytes": e.manifest.bytes,
        "first_build_bytes": first,
        "final_bytes": last,
        "max_bytes": sizes.iter().max(),
        "growth_bytes": last as i64 - first as i64,
        "growth_ratio": harness::r1(last as f64 / first as f64 * 10.0) / 10.0,
        "sizes": sizes,
    });
    harness::emit("index_growth", v.clone());
    v
}

/// Measurement only: prints the size series, asserts the index exists.
#[test]
fn index_size_is_measured() {
    let cycles = harness::env_usize("SUBSTRATE_CYCLES", 10).min(4);
    let v = measure(cycles);
    assert!(v["final_bytes"].as_u64().unwrap() > 0, "no index file: {v}");
}

/// Repeated updates do not grow the file beyond the data they add.
/// Allows 25% slack over the first build plus the new claims.
#[test]
fn index_does_not_grow_across_rebuilds() {
    let v = measure(harness::env_usize("SUBSTRATE_CYCLES", 10));
    let first = v["first_build_bytes"].as_u64().unwrap();
    let last = v["final_bytes"].as_u64().unwrap();
    assert!(
        last as f64 <= first as f64 * 1.25,
        "index grew from {first} to {last} bytes over {} cycles",
        v["cycles"]
    );
}
