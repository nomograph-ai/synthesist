//! Staleness signal: an edit that keeps every log's line count (and
//! here even its byte length) the same must be noticed.
//!
//! Before substrate t4, `heads::current_heads` hashed asserter directory
//! names and per-log LINE COUNTS. Any change that preserved the count --
//! a `git pull` that rewrites a line, a hand fix, a rebase that swaps one
//! claim for another -- left the signal unchanged, so `Gamma::open` kept
//! serving the old index. The per-log signal (length, prefix hash, file
//! metadata) catches it.
//!
//! The test builds an on-disk index, rewrites one claim's value in
//! place (same number of lines, same length), reopens the index, and
//! asks for the value. Expected: the new value.
//!
//! Run: `cargo test -p nomograph-claim --test heads_staleness --
//!       --include-ignored --nocapture`

use nomograph_claim::gamma::Gamma;
use nomograph_claim::heads;
use nomograph_claim::log::LogWriter;
use serde_json::json;

const ASSERTER: &str = "user:local:bench:stale";

fn claim(id: &str, summary: &str) -> serde_json::Value {
    json!({
        "@id": format!("synthesist:claim/{id}"),
        "@type": "synthesist:Task",
        "prov:generatedAtTime": "2026-12-09T00:00:00.000Z",
        "prov:wasAttributedTo": format!("asserter:{ASSERTER}"),
        "synthesist:summary": summary,
    })
}

/// Returns (heads changed?, summary served after reopen).
fn edit_in_place() -> (bool, Option<String>) {
    let tmp = tempfile::tempdir().unwrap();
    let claims = tmp.path().join("claims");
    std::fs::create_dir_all(&claims).unwrap();
    let w = LogWriter::new(&claims).unwrap();
    w.append(ASSERTER, &claim("a", "before")).unwrap();
    w.append(ASSERTER, &claim("b", "unchanged")).unwrap();
    let index = claims.join("_view.gamma");

    let g = Gamma::open(&index, &claims).unwrap();
    assert_eq!(
        g.scalar("synthesist:claim/a", "synthesist:summary")
            .unwrap()
            .as_deref(),
        Some("before")
    );
    drop(g);

    let heads_before = heads::current_heads(&claims).unwrap();
    let log = claims.join("user-local-bench-stale/log.jsonl");
    let body = std::fs::read_to_string(&log).unwrap();
    let edited = body.replace("\"before\"", "\"after!\"");
    assert_ne!(body, edited);
    assert_eq!(body.lines().count(), edited.lines().count());
    std::fs::write(&log, edited).unwrap();
    let heads_after = heads::current_heads(&claims).unwrap();

    let g = Gamma::open(&index, &claims).unwrap();
    let served = g
        .scalar("synthesist:claim/a", "synthesist:summary")
        .unwrap();
    println!(
        "SUBSTRATE_RESULT {}",
        json!({
            "test": "staleness",
            "heads_changed": heads_before != heads_after,
            "served": served,
            "expected": "after!",
            "noticed": served.as_deref() == Some("after!"),
        })
    );
    (heads_before != heads_after, served)
}

/// Desired end state: a same-line-count edit moves the signal and the
/// reopened index serves the new value. Passes since the per-log signal (t4).
#[test]
fn same_line_count_edit_is_noticed() {
    let (changed, served) = edit_in_place();
    assert!(
        changed,
        "heads signal did not change after an in-place edit"
    );
    assert_eq!(
        served.as_deref(),
        Some("after!"),
        "index still serves the pre-edit value"
    );
}
