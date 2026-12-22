//! Append latency versus log size (print-only measurement).
//!
//! Pre-fills one asserter log with `size` production-sized (~1 KB)
//! lines, then times `SUBSTRATE_COST_APPENDS` (default 20) appends and
//! prints the median and max per append as one `SUBSTRATE_RESULT` line
//! per size. Asserts nothing about timing; it only checks that every
//! append landed, so it is cheap enough to run by default.
//!
//! The temp directory honours `TMPDIR`. On tmpfs `fsync` is free and
//! the numbers isolate the per-append I/O volume; point `TMPDIR` at a
//! disk-backed directory to include real `fsync` cost.
//!
//! Sizes default to 0, 1000 and 10000 lines; override with
//! `SUBSTRATE_COST_SIZES=0,1000,10000,50000`.
//!
//! Run: `cargo test -p nomograph-claim --release --test append_cost
//!       -- --nocapture`

use std::io::Write;
use std::time::Instant;

use nomograph_claim::log::LogWriter;
use serde_json::{Value, json};

const ASSERTER: &str = "user:local:bench:cost";

fn doc(tag: &str, i: usize) -> Value {
    json!({
        "@context": {"synthesist": "https://nomograph.org/synthesist/",
                     "prov": "http://www.w3.org/ns/prov#"},
        "@id": format!("synthesist:claim/cost-{tag}-{i:06}"),
        "@type": "synthesist:Discovery",
        "prov:generatedAtTime": "2026-12-09T00:00:00.000Z",
        "prov:wasAttributedTo": format!("asserter:{ASSERTER}"),
        "synthesist:finding": "x".repeat(700),
    })
}

fn sizes() -> Vec<usize> {
    std::env::var("SUBSTRATE_COST_SIZES")
        .ok()
        .map(|s| s.split(',').filter_map(|v| v.trim().parse().ok()).collect())
        .unwrap_or_else(|| vec![0, 1_000, 10_000])
}

#[test]
fn append_latency_vs_log_size() {
    let appends: usize = std::env::var("SUBSTRATE_COST_APPENDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    for size in sizes() {
        let tmp = tempfile::tempdir().unwrap();
        let claims = tmp.path().join("claims");
        let dir = claims.join("user-local-bench-cost");
        std::fs::create_dir_all(&dir).unwrap();
        // Pre-fill directly: building a large log through the writer is
        // itself what is being measured.
        {
            let mut f =
                std::io::BufWriter::new(std::fs::File::create(dir.join("log.jsonl")).unwrap());
            for i in 0..size {
                serde_json::to_writer(&mut f, &doc("fill", i)).unwrap();
                f.write_all(b"\n").unwrap();
            }
            f.flush().unwrap();
        }
        let log_bytes = std::fs::metadata(dir.join("log.jsonl")).unwrap().len();

        let w = LogWriter::new(&claims).unwrap();
        let mut us: Vec<f64> = Vec::with_capacity(appends);
        for i in 0..appends {
            let d = doc("new", i);
            let t = Instant::now();
            w.append(ASSERTER, &d).unwrap();
            us.push(t.elapsed().as_secs_f64() * 1e6);
        }
        us.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = us[us.len() / 2];
        let max = us[us.len() - 1];

        let body = std::fs::read_to_string(dir.join("log.jsonl")).unwrap();
        assert_eq!(body.lines().count(), size + appends);

        println!(
            "SUBSTRATE_RESULT {}",
            json!({
                "test": "append_cost",
                "log_lines": size,
                "log_bytes": log_bytes,
                "appends": appends,
                "median_us": median.round(),
                "max_us": max.round(),
            })
        );
    }
}
