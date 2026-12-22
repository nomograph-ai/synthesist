//! Cost of the staleness check on a warm, unchanged estate.
//!
//! Builds the gamma index, waits out the racy window
//! (`heads::RACY_MARGIN_NS`) and opens it once so the stored per-log
//! records are trusted, then times (median of `SUBSTRATE_REPS`,
//! default 5):
//!
//! - `check_ms`: the staleness check alone (`heads::changes` against
//!   the stored signal)
//! - `open_ms`: a warm `Gamma::open` (open the index file + the check)
//!
//! and reports how many logs the check read (`logs_read`; the metadata
//! fast path reads none). For reference, the line-count signal this
//! replaced read every byte of every log: `check_ms` 0.5 (small) and
//! 21 ms (large, 2,300 logs, 50 MB) on the machine the baseline was
//! taken on.
//!
//! Run: `SUBSTRATE_ESTATE=large cargo test --release --test
//!       substrate_staleness_cost -- --nocapture`

mod substrate;

use std::time::{Duration, Instant};

use nomograph_claim::gamma::Gamma;
use nomograph_claim::heads;
use serde_json::json;
use substrate::harness::{self, Estate};

#[test]
fn staleness_check_cost_is_measured() {
    let reps = harness::env_usize("SUBSTRATE_REPS", 5).max(1);
    let e = Estate::from_env();
    let claims = e.claims();
    let index = e.index_path();
    drop(Gamma::open(&index, &claims).unwrap());
    std::thread::sleep(
        Duration::from_nanos(heads::RACY_MARGIN_NS as u64) + Duration::from_millis(300),
    );
    // Confirms the racy records by content and stores refreshed ones.
    drop(Gamma::open(&index, &claims).unwrap());
    let stored = Gamma::open(&index, &claims)
        .unwrap()
        .stored_signal()
        .unwrap()
        .expect("stored signal");

    let mut check = Vec::new();
    let mut open = Vec::new();
    let mut logs_read = 0;
    for _ in 0..reps {
        let t = Instant::now();
        let ch = heads::changes(&claims, &stored).unwrap();
        check.push(harness::ms(t));
        assert!(ch.is_empty(), "nothing changed: {:?}", ch.changes);
        logs_read = logs_read.max(ch.logs_read);
        let t = Instant::now();
        drop(Gamma::open(&index, &claims).unwrap());
        open.push(harness::ms(t));
    }
    harness::emit(
        "staleness_cost",
        json!({
            "estate": e.params.name,
            "profile": harness::profile(),
            "logs": e.manifest.logs,
            "log_bytes": e.manifest.bytes,
            "reps": reps,
            "check_ms": harness::r1(harness::pct(&check, 50.0)),
            "open_ms": harness::r1(harness::pct(&open, 50.0)),
            "logs_read": logs_read,
        }),
    );
    assert_eq!(
        logs_read, 0,
        "a warm unchanged check must not read log bytes"
    );
}
