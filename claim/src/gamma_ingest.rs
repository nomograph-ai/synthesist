//! Turning log lines into gamma index entries: the single derivation
//! behind both a full rebuild ([`fill`]) and an incremental update
//! ([`apply`]).
//!
//! ## What the index holds
//!
//! For every log, the claims are the lines of the bytes its stored
//! record vouches for (`[0, len)`): each `\n`-terminated line, plus the
//! unterminated trailing line if there is one, that parses as a JSON
//! object with a string `@id` (exactly what `log::LogReader` yields).
//! Every claim line has a [`Position`]: its log, in the log reader's
//! order (genesis first, then asserter directories by name), then its
//! byte offset in that log. From the set of claim lines:
//!
//! - `docs[id]` is the doc of the line with the GREATEST position among
//!   the lines carrying `id` (the last one the log reader yields: "the
//!   last line wins"), and `docpos[id]` is that position;
//! - `pos` / `pso` hold the UNION of the triples of every line, so a
//!   duplicate `@id` contributes the triples of all its versions (as a
//!   full rebuild always has);
//! - `logsig[log]` is the record of the bytes the lines came from.
//!
//! Max and set union are commutative, associative and idempotent, so
//! the result depends only on the SET of claim lines: not on the order
//! in which logs or lines are ingested, and not on a line being
//! ingested twice. An update that ingests only the lines appended since
//! the stored records therefore produces exactly the index a full
//! rebuild of the same bytes produces.
//!
//! ## When an update is not possible
//!
//! An update can only ADD lines. It refuses (the caller rebuilds in
//! full) when a log was removed or rewritten, when a log changed again
//! between the check and the read so that the stored prefix no longer
//! matches, or when the unterminated trailing line the index holds as a
//! claim was extended into something else (only a foreign writer does
//! that: `log::LogWriter` terminates a torn tail before appending).
//! A partial trailing line that did not parse was never indexed; the
//! update re-reads it from the last line start (`line_end`) and indexes
//! it once it is complete.

use std::cmp::Ordering;
use std::path::Path;

use anyhow::{Context, Result};
use redb::{Database, ReadableDatabase, ReadableTable, Table};
use serde_json::{Map, Value};

use crate::gamma::{
    self, DOCPOS, DOCS, GENERATED_AT_PRED, INDEX_FORMAT, LOGS, META, META_FORMAT_KEY,
    META_SIGNAL_KEY, POS, PSO, RebuildStats, SEP, is_canonical_datetime,
};
use crate::heads::{self, LogChange, LogChanges, LogSignal};

/// Where a claim line sits in the log union: its log (in log-reader
/// order) and its byte offset in that log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Position {
    /// Relative log key (`genesis.jsonld`, `<dir>/log.jsonl`).
    pub(crate) log: String,
    /// Byte offset of the line's first byte.
    pub(crate) offset: u64,
}

/// The log reader's order of a log key: genesis first, then asserter
/// directories by name (byte order, as `PathBuf` sorts them).
fn log_rank(key: &str) -> (u8, &str) {
    if key == "genesis.jsonld" {
        return (0, "");
    }
    match key.strip_suffix("/log.jsonl") {
        Some(dir) => (1, dir),
        None => (2, key),
    }
}

impl Ord for Position {
    fn cmp(&self, other: &Self) -> Ordering {
        log_rank(&self.log)
            .cmp(&log_rank(&other.log))
            .then(self.offset.cmp(&other.offset))
    }
}

impl PartialOrd for Position {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Position {
    /// `"<offset> <log key>"` (the key may contain spaces; the offset
    /// cannot).
    fn encode(&self) -> String {
        format!("{} {}", self.offset, self.log)
    }

    fn decode(s: &str) -> Option<Self> {
        let (offset, log) = s.split_once(' ')?;
        Some(Self {
            log: log.to_string(),
            offset: offset.parse().ok()?,
        })
    }
}

/// What one log line is.
#[derive(Debug, PartialEq)]
enum Line {
    /// Empty or whitespace only: skipped, not a failure.
    Blank,
    /// Not UTF-8, not JSON, not an object, or no string `@id`.
    Bad,
    /// A claim: its `@id` and its fields.
    Claim(String, Map<String, Value>),
}

fn parse_line(line: &[u8]) -> Line {
    let Ok(text) = std::str::from_utf8(line) else {
        return Line::Bad;
    };
    if text.trim().is_empty() {
        return Line::Blank;
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(obj)) => match obj.get("@id").and_then(Value::as_str) {
            Some(id) => Line::Claim(id.to_string(), obj),
            None => Line::Bad,
        },
        _ => Line::Bad,
    }
}

/// The line of `bytes` starting at `start`: up to (not including) the
/// next `\n`, or to the end. Returns the line and where the next starts.
fn line_at(bytes: &[u8], start: usize) -> (&[u8], usize) {
    match bytes[start..].iter().position(|&b| b == b'\n') {
        Some(i) => (&bytes[start..start + i], start + i + 1),
        None => (&bytes[start..], bytes.len()),
    }
}

/// The index tables a write transaction ingests into.
pub(crate) struct Tables<'t> {
    pos: Table<'t, &'static str, ()>,
    pso: Table<'t, &'static str, ()>,
    docs: Table<'t, &'static str, &'static str>,
    docpos: Table<'t, &'static str, &'static str>,
}

impl<'t> Tables<'t> {
    pub(crate) fn open(w: &'t redb::WriteTransaction) -> Result<Self> {
        Ok(Self {
            pos: w.open_table(POS).context("open pos table")?,
            pso: w.open_table(PSO).context("open pso table")?,
            docs: w.open_table(DOCS).context("open docs table")?,
            docpos: w.open_table(DOCPOS).context("open docpos table")?,
        })
    }

    /// Index one claim line found at `at`.
    fn ingest_claim(
        &mut self,
        at: &Position,
        id: &str,
        obj: &Map<String, Value>,
        stats: &mut RebuildStats,
    ) -> Result<()> {
        // The doc: the greatest position wins (see the module docs).
        let newer = match self.docpos.get(id).context("read docpos")? {
            Some(v) => Position::decode(v.value()).is_none_or(|held| *at >= held),
            None => true,
        };
        if newer {
            let doc_json = serde_json::to_string(obj).context("serialize claim doc")?;
            self.docs
                .insert(id, doc_json.as_str())
                .context("insert into docs table")?;
            self.docpos
                .insert(id, at.encode().as_str())
                .context("insert into docpos table")?;
        }
        // The triples: a union over every line.
        for (pred, value) in obj {
            if pred == "@id" || pred == "@context" {
                continue;
            }
            if pred == GENERATED_AT_PRED
                && let Some(ts) = value.as_str()
                && !is_canonical_datetime(ts)
            {
                stats.datetime_violations += 1;
            }
            for o in gamma::scalar_members(value) {
                let pos_key = format!("{pred}{SEP}{o}{SEP}{id}");
                let pso_key = format!("{pred}{SEP}{id}{SEP}{o}");
                self.pos
                    .insert(pos_key.as_str(), ())
                    .context("insert pos")?;
                self.pso
                    .insert(pso_key.as_str(), ())
                    .context("insert pso")?;
                stats.triples_count += 1;
            }
        }
        stats.claims_loaded += 1;
        Ok(())
    }

    /// Index every line of `bytes` (one log's content) from offset
    /// `start`, which must be a line start, to the end, including an
    /// unterminated trailing line.
    fn ingest_from(
        &mut self,
        log: &str,
        bytes: &[u8],
        start: usize,
        stats: &mut RebuildStats,
    ) -> Result<()> {
        let mut at = start;
        while at < bytes.len() {
            let (line, next) = line_at(bytes, at);
            match parse_line(line) {
                Line::Blank => {}
                Line::Bad => stats.parse_failures += 1,
                Line::Claim(id, obj) => {
                    let p = Position {
                        log: log.to_string(),
                        offset: at as u64,
                    };
                    self.ingest_claim(&p, &id, &obj, stats)?;
                }
            }
            at = next;
        }
        Ok(())
    }
}

fn empty_stats() -> RebuildStats {
    RebuildStats {
        claims_loaded: 0,
        triples_count: 0,
        parse_failures: 0,
        datetime_violations: 0,
    }
}

/// Full rebuild: ingest every log under `claims_dir` into `db`, which
/// must be a FRESH (empty) database, and record per log the signal of
/// exactly the bytes ingested. One write transaction.
pub(crate) fn fill(db: &Database, claims_dir: &Path) -> Result<RebuildStats> {
    let mut stats = empty_stats();
    let w = db.begin_write().context("begin gamma write txn")?;
    {
        let mut t = Tables::open(&w)?;
        let mut logs = w.open_table(LOGS).context("open logsig table")?;
        let mut meta = w.open_table(META).context("open meta table")?;
        for (key, path) in heads::log_sources(claims_dir)? {
            let Some((rec, bytes)) = heads::read_log(&path)? else {
                continue;
            };
            t.ingest_from(&key, &bytes, 0, &mut stats)?;
            logs.insert(key.as_str(), rec.encode().as_str())
                .context("record log signal")?;
        }
        meta.insert(META_SIGNAL_KEY, heads::SIGNAL_VERSION)
            .context("record signal version in meta")?;
        meta.insert(META_FORMAT_KEY, INDEX_FORMAT)
            .context("record index format in meta")?;
    }
    w.commit().context("commit gamma rebuild")?;
    Ok(stats)
}

/// True when `ch` can be applied by [`apply`]: logs were only added or
/// appended to (or not changed at all).
pub(crate) fn appends_only(ch: &LogChanges) -> bool {
    ch.changes
        .values()
        .all(|c| matches!(c, LogChange::Added | LogChange::Appended { .. }))
}

/// Incremental update: bring `db`, whose stored signal must be
/// `expected`, up to date with the logs under `claims_dir` by indexing
/// only the lines added since, as listed in `ch` (the change set of
/// `expected` against the logs). One write transaction.
///
/// Returns `None`, having written nothing, when an update cannot
/// reproduce a full rebuild (see the module docs): the caller rebuilds.
pub(crate) fn apply(
    db: &Database,
    claims_dir: &Path,
    expected: &LogSignal,
    ch: &LogChanges,
) -> Result<Option<RebuildStats>> {
    if !appends_only(ch) {
        return Ok(None);
    }
    {
        let r = db.begin_read().context("begin gamma read txn")?;
        if gamma::stored_signal_in(&r)?.as_ref() != Some(expected) {
            return Ok(None);
        }
    }
    let mut stats = empty_stats();
    let w = db.begin_write().context("begin gamma write txn")?;
    {
        let mut t = Tables::open(&w)?;
        let mut logs = w.open_table(LOGS).context("open logsig table")?;
        for (key, change) in &ch.changes {
            let Some((rec, bytes)) = heads::read_log(&claims_dir.join(key))? else {
                // Gone since the check: a removal, not an append.
                return Ok(None);
            };
            let start = match change {
                LogChange::Added => 0,
                LogChange::Appended { .. } => {
                    let Some(held) = expected.logs.get(key) else {
                        return Ok(None);
                    };
                    match resume_offset(held, &bytes) {
                        Some(s) => s,
                        None => return Ok(None),
                    }
                }
                LogChange::Removed | LogChange::Rewritten => return Ok(None),
            };
            t.ingest_from(key, &bytes, start, &mut stats)?;
            logs.insert(key.as_str(), rec.encode().as_str())
                .context("record log signal")?;
        }
        // Unchanged logs re-confirmed by content: keep the better record.
        for key in &ch.refreshed {
            if let Some(rec) = ch.current.logs.get(key) {
                logs.insert(key.as_str(), rec.encode().as_str())
                    .context("refresh log signal")?;
            }
        }
    }
    w.commit().context("commit gamma update")?;
    Ok(Some(stats))
}

/// Where to resume indexing a log the index holds `held` of, given its
/// current `bytes`; `None` when only a full rebuild is correct.
///
/// The bytes `held` vouches for must still be a prefix. Indexing
/// resumes at the start of the last line it held (`held.line_end`). If
/// that line was unterminated and indexed as a claim, the line now
/// starting there must still be the same claim (it was only terminated,
/// perhaps after trailing whitespace); a changed claim would leave the
/// old one's triples behind.
fn resume_offset(held: &heads::LogRecord, bytes: &[u8]) -> Option<usize> {
    let len = usize::try_from(held.len).ok()?;
    let line_end = usize::try_from(held.line_end).ok()?;
    if bytes.len() < len || line_end > len || heads::hash_hex(&bytes[..len]) != held.hash {
        return None;
    }
    if let Line::Claim(id, obj) = parse_line(&bytes[line_end..len]) {
        match parse_line(line_at(bytes, line_end).0) {
            Line::Claim(id2, obj2) if id2 == id && obj2 == obj => {}
            _ => return None,
        }
    }
    Some(line_end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(log: &str, offset: u64) -> Position {
        Position {
            log: log.to_string(),
            offset,
        }
    }

    #[test]
    fn positions_follow_the_log_reader_order() {
        // genesis first, then directory names in byte order (a name
        // that is a prefix of another sorts first), then offsets.
        let mut v = vec![
            p("a-b/log.jsonl", 0),
            p("a/log.jsonl", 9),
            p("genesis.jsonld", 100),
            p("a/log.jsonl", 3),
            p("b/log.jsonl", 0),
        ];
        v.sort();
        assert_eq!(
            v,
            vec![
                p("genesis.jsonld", 100),
                p("a/log.jsonl", 3),
                p("a/log.jsonl", 9),
                p("a-b/log.jsonl", 0),
                p("b/log.jsonl", 0),
            ]
        );
        let mut dirs = vec![
            std::path::PathBuf::from("c/a-b"),
            std::path::PathBuf::from("c/a"),
        ];
        dirs.sort();
        assert_eq!(dirs[0], std::path::PathBuf::from("c/a"));
    }

    #[test]
    fn position_encoding_round_trips() {
        let x = p("odd name with spaces/log.jsonl", 42);
        assert_eq!(Position::decode(&x.encode()), Some(x));
        assert_eq!(Position::decode("x y"), None);
    }

    #[test]
    fn lines_classify() {
        assert_eq!(parse_line(b"  \r"), Line::Blank);
        assert_eq!(parse_line(b"{\"partial\":"), Line::Bad);
        assert_eq!(parse_line(b"[1]"), Line::Bad);
        assert_eq!(parse_line(b"{\"@id\":1}"), Line::Bad);
        assert_eq!(parse_line(&[0xff, b'{']), Line::Bad);
        assert!(matches!(parse_line(b"{\"@id\":\"x\"}\r"), Line::Claim(id, _) if id == "x"));
    }

    fn held(bytes: &[u8]) -> heads::LogRecord {
        heads::LogRecord {
            len: bytes.len() as u64,
            hash: heads::hash_hex(bytes),
            line_end: bytes
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(0, |i| i as u64 + 1),
            stat: None,
            captured_ns: 0,
        }
    }

    /// Every table of `db` except `logsig` and `meta`, as sorted pairs.
    fn dump(db: &Database) -> Vec<(String, Vec<(String, String)>)> {
        let r = db.begin_read().unwrap();
        let mut out = Vec::new();
        for (name, t) in [("docs", DOCS), ("docpos", DOCPOS)] {
            let t = r.open_table(t).unwrap();
            let rows = t
                .iter()
                .unwrap()
                .map(|e| {
                    let (k, v) = e.unwrap();
                    (k.value().to_string(), v.value().to_string())
                })
                .collect();
            out.push((name.to_string(), rows));
        }
        for (name, t) in [("pos", POS), ("pso", PSO)] {
            let t = r.open_table(t).unwrap();
            let rows = t
                .iter()
                .unwrap()
                .map(|e| (e.unwrap().0.value().to_string(), String::new()))
                .collect();
            out.push((name.to_string(), rows));
        }
        out
    }

    fn mem_db() -> Database {
        Database::builder()
            .create_with_backend(redb::backends::InMemoryBackend::new())
            .unwrap()
    }

    /// splitmix64: a tiny deterministic generator for the property test.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn random_log(rng: &mut Rng) -> Vec<u8> {
        let mut out = Vec::new();
        for _ in 0..rng.below(12) {
            let line = match rng.below(8) {
                0 => "not json".to_string(),
                1 => "   ".to_string(),
                2 => "[1,2]".to_string(),
                _ => format!(
                    "{{\"@id\":\"c{}\",\"@type\":\"T{}\",\"s\":\"v{}\",\"m\":[\"x{}\",\"y\"]}}",
                    rng.below(6),
                    rng.below(3),
                    rng.below(4),
                    rng.below(3)
                ),
            };
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
        if rng.below(3) == 0 {
            // An unterminated tail: a claim or a torn fragment.
            let t = format!("{{\"@id\":\"c{}\",\"s\":\"tail\"}}", rng.below(6));
            let cut = if rng.below(2) == 0 { t.len() } else { t.len() / 2 };
            out.extend_from_slice(&t.as_bytes()[..cut]);
        }
        out
    }

    /// Line starts of `bytes` (offsets an ingest may resume at).
    fn line_starts(bytes: &[u8]) -> Vec<usize> {
        let mut v = vec![0];
        v.extend(
            bytes
                .iter()
                .enumerate()
                .filter(|(_, b)| **b == b'\n')
                .map(|(i, _)| i + 1)
                .filter(|&i| i < bytes.len()),
        );
        v
    }

    /// The derivation is a function of the set of lines: ingesting the
    /// logs in any order, and re-ingesting any suffix of any log any
    /// number of times, gives the same tables as one pass in log-reader
    /// order.
    #[test]
    fn ingest_is_order_independent_and_idempotent() {
        let keys = [
            "genesis.jsonld",
            "a/log.jsonl",
            "a-b/log.jsonl",
            "aa/log.jsonl",
            "b/log.jsonl",
        ];
        let seeds: u64 = std::env::var("GAMMA_INGEST_SEEDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(200);
        for seed in 0..seeds {
            let mut rng = Rng(seed);
            let logs: Vec<(&str, Vec<u8>)> =
                keys.iter().map(|k| (*k, random_log(&mut rng))).collect();

            let reference = mem_db();
            {
                let w = reference.begin_write().unwrap();
                let mut t = Tables::open(&w).unwrap();
                let mut s = empty_stats();
                for (k, b) in &logs {
                    t.ingest_from(k, b, 0, &mut s).unwrap();
                }
                drop(t);
                w.commit().unwrap();
            }

            let shuffled = mem_db();
            {
                let w = shuffled.begin_write().unwrap();
                let mut t = Tables::open(&w).unwrap();
                let mut s = empty_stats();
                let mut order: Vec<usize> = (0..logs.len()).collect();
                for i in (1..order.len()).rev() {
                    order.swap(i, rng.below(i + 1));
                }
                for &i in &order {
                    let (k, b) = &logs[i];
                    // Some suffixes first (overlap), then the whole log.
                    for _ in 0..rng.below(3) {
                        let starts = line_starts(b);
                        let from = starts[rng.below(starts.len())];
                        t.ingest_from(k, b, from, &mut s).unwrap();
                    }
                    t.ingest_from(k, b, 0, &mut s).unwrap();
                    if rng.below(2) == 0 {
                        t.ingest_from(k, b, 0, &mut s).unwrap();
                    }
                }
                drop(t);
                w.commit().unwrap();
            }
            assert_eq!(dump(&reference), dump(&shuffled), "seed {seed}");
        }
    }

    #[test]
    fn resume_rules() {
        let a = b"{\"@id\":\"a\"}\n".to_vec();
        // Plain append: resume at the end.
        let mut now = a.clone();
        now.extend_from_slice(b"{\"@id\":\"b\"}\n");
        assert_eq!(resume_offset(&held(&a), &now), Some(a.len()));
        // Prefix changed: rebuild.
        let mut other = b"{\"@id\":\"z\"}\n".to_vec();
        other.extend_from_slice(b"{\"@id\":\"b\"}\n");
        assert_eq!(resume_offset(&held(&a), &other), None);
        // Torn tail that never parsed: resume at its start.
        let mut torn = a.clone();
        torn.extend_from_slice(b"{\"@id\":\"b\",\"x\":");
        let mut done = torn.clone();
        done.extend_from_slice(b"1}\n");
        assert_eq!(resume_offset(&held(&torn), &done), Some(a.len()));
        // Unterminated tail that parsed: fine if only terminated ...
        let mut tail = a.clone();
        tail.extend_from_slice(b"{\"@id\":\"b\"}");
        let mut term = tail.clone();
        term.extend_from_slice(b" \n{\"@id\":\"c\"}\n");
        assert_eq!(resume_offset(&held(&tail), &term), Some(a.len()));
        // ... but not if it was extended into a non-claim.
        let mut glued = tail.clone();
        glued.extend_from_slice(b"junk\n");
        assert_eq!(resume_offset(&held(&tail), &glued), None);
    }
}
