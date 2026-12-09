//! The per-log staleness signal as seen through `Gamma`: change sets,
//! the metadata fast path on a warm open, and indexes written by other
//! binaries (upgrade and downgrade).

use std::path::{Path, PathBuf};

use nomograph_claim::gamma::Gamma;
use nomograph_claim::heads::{self, RACY_MARGIN_NS};
use nomograph_claim::log::{LogWriter, dir_name_for_asserter};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde_json::json;

const META: TableDefinition<&str, &str> = TableDefinition::new("meta");
const DOCS: TableDefinition<&str, &str> = TableDefinition::new("docs");
const LOGS: TableDefinition<&str, &str> = TableDefinition::new("logsig");

const A: &str = "user:local:sig:a";
const B: &str = "user:local:sig:b";

fn claim(id: &str, summary: &str) -> serde_json::Value {
    json!({
        "@id": format!("synthesist:claim/{id}"),
        "@type": "synthesist:Task",
        "prov:generatedAtTime": "2026-12-09T00:00:00.000Z",
        "prov:wasAttributedTo": "asserter:user:local:sig",
        "synthesist:summary": summary,
    })
}

fn key(asserter: &str) -> String {
    format!("{}/log.jsonl", dir_name_for_asserter(asserter).unwrap())
}

struct Fx {
    _tmp: tempfile::TempDir,
    claims: PathBuf,
    index: PathBuf,
    w: LogWriter,
}

fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let claims = tmp.path().join("claims");
    std::fs::create_dir_all(&claims).unwrap();
    let w = LogWriter::new(&claims).unwrap();
    w.append(A, &claim("a1", "one")).unwrap();
    w.append(B, &claim("b1", "two")).unwrap();
    let index = claims.join("_view.gamma");
    Fx {
        _tmp: tmp,
        claims,
        index,
        w,
    }
}

fn summary(g: &Gamma, id: &str) -> Option<String> {
    g.scalar(&format!("synthesist:claim/{id}"), "synthesist:summary")
        .unwrap()
}

fn meta_get(index: &Path, k: &str) -> Option<String> {
    let db = Database::open(index).unwrap();
    let r = db.begin_read().unwrap();
    let t = r.open_table(META).unwrap();
    t.get(k).unwrap().map(|v| v.value().to_string())
}

#[test]
fn change_set_reports_append_add_and_remove() {
    let f = fixture();
    let g = Gamma::open(&f.index, &f.claims).unwrap();
    let stored = g.stored_signal().unwrap().expect("signal recorded");
    assert_eq!(stored.logs.len(), 2);
    let a_len = stored.logs[&key(A)].len;

    f.w.append(A, &claim("a2", "three")).unwrap();
    f.w.append("user:local:sig:c", &claim("c1", "four"))
        .unwrap();
    std::fs::remove_file(f.claims.join(key(B))).unwrap();

    let ch = g.log_changes(&f.claims).unwrap().expect("signal present");
    assert_eq!(ch.appended(), vec![(key(A).as_str(), a_len, a_len)]);
    assert_eq!(ch.added(), vec![key("user:local:sig:c").as_str()]);
    assert_eq!(ch.removed(), vec![key(B).as_str()]);
    assert!(ch.rewritten().is_empty());
    drop(g);

    // Reopen: rebuilt, and the removed log's claim is gone.
    let g = Gamma::open(&f.index, &f.claims).unwrap();
    assert_eq!(summary(&g, "a2").as_deref(), Some("three"));
    assert_eq!(summary(&g, "c1").as_deref(), Some("four"));
    assert_eq!(summary(&g, "b1"), None);
    assert!(g.log_changes(&f.claims).unwrap().unwrap().is_empty());
}

/// A warm open with nothing changed reads no log bytes once records are
/// outside the racy window (the first check after the window refreshes
/// them).
#[cfg(unix)]
#[test]
fn warm_unchanged_check_reads_no_log_bytes() {
    let f = fixture();
    // Records are refreshed (a durable index write) only when the logs
    // re-read add up to at least 1 MiB; below that, re-reading is
    // cheaper than the write.
    f.w.append(A, &claim("pad", &"x".repeat(1 << 20))).unwrap();
    drop(Gamma::open(&f.index, &f.claims).unwrap());
    // Records captured right after the writes are racy: confirmed by
    // content.
    let g = Gamma::open(&f.index, &f.claims).unwrap();
    let ch = g.log_changes(&f.claims).unwrap().unwrap();
    assert!(ch.is_empty());
    assert_eq!(ch.logs_read, 2);
    drop(g);

    std::thread::sleep(std::time::Duration::from_nanos(
        RACY_MARGIN_NS as u64 + 300_000_000,
    ));
    // This open confirms by content and refreshes the records ...
    drop(Gamma::open(&f.index, &f.claims).unwrap());
    // ... so the next check is metadata only.
    let g = Gamma::open(&f.index, &f.claims).unwrap();
    let ch = g.log_changes(&f.claims).unwrap().unwrap();
    assert!(ch.is_empty());
    assert_eq!(ch.logs_read, 0, "warm check must not read log bytes");
    assert_eq!(summary(&g, "a1").as_deref(), Some("one"));
}

/// An index written by a binary that predates the per-log signal (meta
/// `heads` = line-count digest, no `signal`, no `logsig`) is rebuilt
/// once, then served from the new signal.
#[test]
fn index_from_older_binary_is_rebuilt_once() {
    let f = fixture();
    {
        let db = Database::create(&f.index).unwrap();
        let w = db.begin_write().unwrap();
        {
            let mut meta = w.open_table(META).unwrap();
            meta.insert("heads", "0123abcd").unwrap();
            let mut docs = w.open_table(DOCS).unwrap();
            let stale = json!({"@id": "synthesist:claim/a1", "synthesist:summary": "stale"});
            docs.insert("synthesist:claim/a1", stale.to_string().as_str())
                .unwrap();
        }
        w.commit().unwrap();
    }
    let mut g = Gamma::open(&f.index, &f.claims).unwrap();
    assert_eq!(summary(&g, "a1").as_deref(), Some("one"));
    let doc = g.doc("synthesist:claim/a1").unwrap().unwrap();
    assert_eq!(doc["synthesist:summary"], "one");
    assert!(g.stored_signal().unwrap().is_some());
    assert!(g.sync(&f.claims).unwrap().is_none(), "rebuilt only once");
    drop(g);
    assert_eq!(
        meta_get(&f.index, "signal").as_deref(),
        Some(heads::SIGNAL_VERSION)
    );
}

/// An older binary decides staleness by comparing meta `heads` with its
/// own line-count digest. A new index never carries `heads`, so that
/// comparison always fails and the older binary rebuilds instead of
/// serving the index. If it does (clearing `meta`), the `signal` marker
/// is gone and this binary rebuilds in turn.
#[test]
fn index_for_older_binary_forces_its_rebuild_and_back() {
    let f = fixture();
    drop(Gamma::open(&f.index, &f.claims).unwrap());
    assert_eq!(meta_get(&f.index, "heads"), None);

    // Simulate the older binary's in-place rebuild: clear meta, write
    // its `heads`, leave the (now stale) logsig table behind, change a
    // doc.
    f.w.append(A, &claim("a2", "added by old binary run"))
        .unwrap();
    {
        let db = Database::create(&f.index).unwrap();
        let w = db.begin_write().unwrap();
        {
            let mut meta = w.open_table(META).unwrap();
            meta.remove("signal").unwrap();
            meta.insert("heads", "old-digest").unwrap();
        }
        w.commit().unwrap();
    }
    let g = Gamma::open(&f.index, &f.claims).unwrap();
    assert_eq!(
        summary(&g, "a2").as_deref(),
        Some("added by old binary run")
    );
    assert!(g.log_changes(&f.claims).unwrap().unwrap().is_empty());
}

/// A malformed stored record (another writer, a corrupted cache) is
/// treated as "no signal": full rebuild, never a partial comparison.
#[test]
fn malformed_record_forces_rebuild() {
    let f = fixture();
    drop(Gamma::open(&f.index, &f.claims).unwrap());
    {
        let db = Database::create(&f.index).unwrap();
        let w = db.begin_write().unwrap();
        {
            let mut logs = w.open_table(LOGS).unwrap();
            logs.insert(key(A).as_str(), "not a record").unwrap();
        }
        w.commit().unwrap();
    }
    let mut g = Gamma::open_in_memory().unwrap();
    assert!(g.sync(&f.claims).unwrap().is_some());
    drop(g);
    let mut g = Gamma::open(&f.index, &f.claims).unwrap();
    assert!(g.stored_signal().unwrap().is_some());
    assert!(g.sync(&f.claims).unwrap().is_none());
}
