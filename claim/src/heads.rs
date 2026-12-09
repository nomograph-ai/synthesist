//! Index staleness check: a per-log signal.
//!
//! The gamma index is a derived projection of the per-asserter logs. To
//! tell whether the projection has fallen behind the logs, the index
//! stores one [`LogRecord`] per log it was built from, and every open
//! compares those records with the logs on disk ([`changes`]).
//!
//! ## The per-log record
//!
//! A record vouches for a byte prefix of one log: `len` bytes whose
//! blake3 hash is `hash`. It also carries the file's metadata (`stat`:
//! length, mtime and ctime with nanoseconds, inode, device) as observed
//! on the same open handle just before those bytes were read, and the
//! wall-clock time of that observation (`captured_ns`).
//!
//! ## Fast path and confirmation
//!
//! For each log, [`changes`] first `stat`s the file. When the metadata is
//! identical to the recorded metadata AND the record is *trusted*, the
//! log is unchanged and its bytes are not read. Otherwise the log is
//! read once and hashed: the hash at the recorded length decides between
//! "unchanged", "appended past the recorded length" and "rewritten".
//!
//! A record is trusted only when the file's mtime and ctime are older
//! than the capture time by at least [`RACY_MARGIN_NS`]. This is git's
//! "racily clean" rule: a same-size rewrite that lands in the same
//! timestamp tick as the recorded one (coarse filesystem clocks, 1-2 s
//! granularity on FAT/HFS+/some NFS) would leave the metadata unchanged,
//! so a record captured that close to the last modification is confirmed
//! by content on every check until it is refreshed by a later check.
//!
//! Cases this covers:
//!
//! - **Same-size, same-mtime rewrite** (hand repair, `touch -d`, coarse
//!   clocks): ctime always moves to "now" on any write and cannot be
//!   set by user space; within the racy window the content is hashed.
//! - **git checkout / rebase / pull**: git writes a new file (new inode,
//!   new ctime), so the metadata differs and the content is hashed.
//!   Restoring identical bytes is recognised as unchanged.
//! - **Files copied between machines** (`cp -a`, rsync, unpacking an
//!   archive): mtime may be preserved but inode and ctime differ, so the
//!   content is hashed; identical bytes count as unchanged.
//! - **Clock changes**: an mtime or ctime in the future relative to the
//!   capture time makes the record untrusted (content is hashed). A clock
//!   stepped backwards after capture would need a later write to land on
//!   exactly the recorded nanosecond ctime with the same size and inode
//!   to be missed.
//! - **A log appended to while it is read**: the metadata is taken from
//!   the open handle before reading and the record covers exactly the
//!   bytes hashed. A later check sees different metadata and a longer
//!   file whose prefix matches: an append. A rebuild captures the records
//!   BEFORE it reads the logs, so the index always holds at least what
//!   the records vouch for; extra lines it may have picked up only cause
//!   one more rebuild later, never stale data.
//! - Platforms without inode/ctime metadata (non-Unix) never take the
//!   fast path: every check hashes every log.
//!
//! ## Change set
//!
//! [`changes`] returns a [`LogChanges`]: per log, whether it was added,
//! removed, rewritten, or appended to past the recorded length with the
//! recorded prefix unchanged ([`LogChange::Appended`]), plus the records
//! describing the logs as they are now ([`LogChanges::current`]), which
//! is what the index stores after a rebuild.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

/// Version tag of the stored per-log signal. The gamma index records it
/// in its `meta` table; an index without it (or with another value) was
/// built by a different binary and is rebuilt.
pub const SIGNAL_VERSION: &str = "logsig-1";

/// A record is trusted for the metadata fast path only if the file's
/// mtime and ctime are at least this much older than the capture time.
/// Two seconds covers the coarsest common filesystem timestamp
/// granularity (FAT, HFS+) and modest client/server clock skew on
/// network filesystems.
pub const RACY_MARGIN_NS: i64 = 2_000_000_000;

/// Read buffer for hashing a log.
const READ_CHUNK: usize = 256 * 1024;

/// File metadata observed for a log. Two equal values mean, short of a
/// write in the same timestamp tick, that the file was not modified in
/// between (see the module docs for the racy window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    /// File length in bytes.
    pub len: u64,
    /// Modification time, nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
    /// Inode change time, nanoseconds since the Unix epoch.
    pub ctime_ns: i64,
    /// Inode number.
    pub ino: u64,
    /// Device id.
    pub dev: u64,
}

impl FileStat {
    /// Metadata of `m`, or `None` on platforms that do not expose ctime
    /// and inode (the fast path is then never taken).
    #[cfg(unix)]
    fn of(m: &fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            len: m.len(),
            mtime_ns: ns(m.mtime(), m.mtime_nsec()),
            ctime_ns: ns(m.ctime(), m.ctime_nsec()),
            ino: m.ino(),
            dev: m.dev(),
        })
    }

    /// Non-Unix: no trustworthy change time; always confirm by content.
    #[cfg(not(unix))]
    fn of(_m: &fs::Metadata) -> Option<Self> {
        None
    }
}

#[cfg(unix)]
fn ns(secs: i64, nsec: i64) -> i64 {
    secs.saturating_mul(1_000_000_000).saturating_add(nsec)
}

fn now_ns() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_nanos()).unwrap_or(i64::MAX),
        // Clock before 1970: nothing can be trusted against it.
        Err(_) => i64::MIN,
    }
}

/// What the index knows about one log: a hashed byte prefix plus the
/// metadata observed when it was hashed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    /// Number of bytes of the log this record vouches for.
    pub len: u64,
    /// blake3 (hex) of bytes `[0, len)`.
    pub hash: String,
    /// Offset just past the last `\n` within `[0, len)`; equals `len`
    /// when the log ends with a newline. An incremental indexer resumes
    /// parsing here (a partial trailing line is re-read).
    pub line_end: u64,
    /// File metadata from the handle the bytes were read through, taken
    /// before reading. `None` where the platform gives no ctime/inode.
    pub stat: Option<FileStat>,
    /// Wall-clock time (ns since the Unix epoch) taken just before
    /// `stat`.
    pub captured_ns: i64,
}

impl LogRecord {
    /// True when a metadata match is enough to call the log unchanged:
    /// the record has metadata and it was captured comfortably after the
    /// file's last modification (outside the racy window).
    pub fn stat_trusted(&self) -> bool {
        match self.stat {
            Some(s) => {
                let newest = s.mtime_ns.max(s.ctime_ns);
                newest < self.captured_ns.saturating_sub(RACY_MARGIN_NS)
            }
            None => false,
        }
    }

    /// Compact single-line encoding stored in the index:
    /// `<len> <line_end> <hash> <captured_ns> <stat>` where `<stat>` is
    /// `<len>,<mtime_ns>,<ctime_ns>,<ino>,<dev>` or `-`.
    pub fn encode(&self) -> String {
        let stat = match self.stat {
            Some(s) => format!(
                "{},{},{},{},{}",
                s.len, s.mtime_ns, s.ctime_ns, s.ino, s.dev
            ),
            None => "-".to_string(),
        };
        format!(
            "{} {} {} {} {}",
            self.len, self.line_end, self.hash, self.captured_ns, stat
        )
    }

    /// Parse [`Self::encode`] output. `None` on any malformed field (the
    /// caller treats the whole stored signal as absent and rebuilds).
    pub fn decode(s: &str) -> Option<Self> {
        let mut it = s.split(' ');
        let len = it.next()?.parse().ok()?;
        let line_end = it.next()?.parse().ok()?;
        let hash = it.next()?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let captured_ns = it.next()?.parse().ok()?;
        let stat = match it.next()? {
            "-" => None,
            st => {
                let mut f = st.split(',');
                let s = FileStat {
                    len: f.next()?.parse().ok()?,
                    mtime_ns: f.next()?.parse().ok()?,
                    ctime_ns: f.next()?.parse().ok()?,
                    ino: f.next()?.parse().ok()?,
                    dev: f.next()?.parse().ok()?,
                };
                if f.next().is_some() {
                    return None;
                }
                Some(s)
            }
        };
        if it.next().is_some() {
            return None;
        }
        Some(Self {
            len,
            hash: hash.to_string(),
            line_end,
            stat,
            captured_ns,
        })
    }
}

/// The per-log signal of a log union: one record per log, keyed by the
/// log's path relative to the claims directory (`genesis.jsonld`,
/// `<asserter-dir>/log.jsonl`), `/`-separated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogSignal {
    /// Records by relative log path.
    pub logs: BTreeMap<String, LogRecord>,
}

impl LogSignal {
    /// One digest over every (path, length, hash): equal digests mean
    /// the record sets vouch for the same bytes.
    pub fn digest(&self) -> String {
        let mut h = blake3::Hasher::new();
        for (k, r) in &self.logs {
            h.update(k.as_bytes());
            h.update(b"\0");
            h.update(&r.len.to_le_bytes());
            h.update(r.hash.as_bytes());
            h.update(b"\n");
        }
        h.finalize().to_hex().to_string()
    }
}

/// How one log differs from its stored record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogChange {
    /// A log with no stored record.
    Added,
    /// A stored log that no longer exists.
    Removed,
    /// The log is longer than the recorded length and its first
    /// `prev_len` bytes still hash to the recorded hash: a pure append.
    /// New data starts at `prev_len`; the last complete line recorded
    /// ends at `prev_line_end`.
    Appended { prev_len: u64, prev_line_end: u64 },
    /// Anything else: the recorded prefix changed or the log shrank.
    Rewritten,
}

/// Result of comparing a stored [`LogSignal`] with the logs on disk.
#[derive(Debug, Clone, Default)]
pub struct LogChanges {
    /// Every log that differs, by relative path. Empty when the stored
    /// signal still describes the logs.
    pub changes: BTreeMap<String, LogChange>,
    /// Records for the logs as they are now. Unchanged logs keep their
    /// stored record unless it was re-confirmed (see `refreshed`).
    pub current: LogSignal,
    /// Unchanged logs whose content was re-read and confirmed and whose
    /// new record is trusted for the fast path; the stored record can be
    /// replaced by the one in `current` so later checks skip the read.
    pub refreshed: Vec<String>,
    /// Number of logs whose bytes were read by this check.
    pub logs_read: usize,
}

impl LogChanges {
    /// True when no log was added, removed, rewritten or appended to.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Relative paths of logs with the given kind of change.
    fn paths(&self, pred: impl Fn(&LogChange) -> bool) -> Vec<&str> {
        self.changes
            .iter()
            .filter(|(_, c)| pred(c))
            .map(|(k, _)| k.as_str())
            .collect()
    }

    /// Logs that have no stored record.
    pub fn added(&self) -> Vec<&str> {
        self.paths(|c| *c == LogChange::Added)
    }

    /// Logs with a stored record that are gone.
    pub fn removed(&self) -> Vec<&str> {
        self.paths(|c| *c == LogChange::Removed)
    }

    /// Logs whose recorded prefix changed (or that shrank).
    pub fn rewritten(&self) -> Vec<&str> {
        self.paths(|c| *c == LogChange::Rewritten)
    }

    /// Logs appended to past the recorded length, with the recorded
    /// prefix unchanged: `(path, prev_len, prev_line_end)`.
    pub fn appended(&self) -> Vec<(&str, u64, u64)> {
        self.changes
            .iter()
            .filter_map(|(k, c)| match c {
                LogChange::Appended {
                    prev_len,
                    prev_line_end,
                } => Some((k.as_str(), *prev_len, *prev_line_end)),
                _ => None,
            })
            .collect()
    }
}

/// Enumerate the logs the log reader reads, as `(relative key, path)`.
///
/// Must agree with `log::LogReader`'s source enumeration: the top-level
/// `genesis.jsonld` if present, then `<dir>/log.jsonl` for every
/// directory under `claims_dir` whose name does not start with `_` or
/// `.`. Order does not matter here (records are keyed by path).
pub fn log_sources(claims_dir: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(claims_dir) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e).with_context(|| format!("read {}", claims_dir.display())),
    };
    let genesis = claims_dir.join("genesis.jsonld");
    if genesis.is_file() {
        out.push(("genesis.jsonld".to_string(), genesis));
    }
    for entry in entries {
        let entry = entry.with_context(|| format!("read {}", claims_dir.display()))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('_') || name.starts_with('.') {
            continue;
        }
        // d_type avoids a stat per entry; follow symlinks like
        // `Path::is_dir` (what the log reader uses) does.
        let is_dir = match entry.file_type() {
            Ok(t) if t.is_dir() => true,
            Ok(t) if t.is_symlink() => entry.path().is_dir(),
            Ok(_) => false,
            Err(_) => entry.path().is_dir(),
        };
        if !is_dir {
            continue;
        }
        out.push((format!("{name}/log.jsonl"), entry.path().join("log.jsonl")));
    }
    Ok(out)
}

/// Outcome of reading one log in full.
struct Hashed {
    record: LogRecord,
    /// blake3 (hex) of bytes `[0, at)` when the file has at least `at`
    /// bytes (`at` is the caller's recorded length).
    prefix_hash: Option<String>,
}

/// Read and hash `path`. Returns `None` if the file does not exist.
/// When `at` is given, also returns the hash of the first `at` bytes.
fn hash_log(path: &Path, at: Option<u64>) -> Result<Option<Hashed>> {
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
    };
    let captured_ns = now_ns();
    let meta = f
        .metadata()
        .with_context(|| format!("stat {}", path.display()))?;
    if !meta.is_file() {
        return Ok(None);
    }
    let stat = FileStat::of(&meta);

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; READ_CHUNK];
    let mut len: u64 = 0;
    let mut line_end: u64 = 0;
    let mut prefix_hash = if at == Some(0) {
        Some(hasher.finalize().to_hex().to_string())
    } else {
        None
    };
    loop {
        let n = match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let chunk = &buf[..n];
        // Split the chunk at the caller's recorded length so the prefix
        // hash comes out of the same single pass.
        let mut rest = chunk;
        if let Some(at) = at
            && prefix_hash.is_none()
            && len < at
            && len + n as u64 >= at
        {
            let k = (at - len) as usize;
            hasher.update(&rest[..k]);
            prefix_hash = Some(hasher.finalize().to_hex().to_string());
            rest = &rest[k..];
        }
        hasher.update(rest);
        if let Some(i) = chunk.iter().rposition(|&b| b == b'\n') {
            line_end = len + i as u64 + 1;
        }
        len += n as u64;
    }
    Ok(Some(Hashed {
        record: LogRecord {
            len,
            hash: hasher.finalize().to_hex().to_string(),
            line_end,
            stat,
            captured_ns,
        },
        prefix_hash,
    }))
}

/// Read `path` whole and return its bytes with the record describing
/// exactly those bytes (metadata taken from the same handle before
/// reading, as [`capture`] does). `None` if the file does not exist or
/// is not a regular file.
///
/// The index ingests from these bytes, so the record it stores always
/// vouches for exactly what it indexed: there is no window between
/// hashing a log and reading it.
pub(crate) fn read_log(path: &Path) -> Result<Option<(LogRecord, Vec<u8>)>> {
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("open {}", path.display())),
    };
    let captured_ns = now_ns();
    let meta = f
        .metadata()
        .with_context(|| format!("stat {}", path.display()))?;
    if !meta.is_file() {
        return Ok(None);
    }
    let stat = FileStat::of(&meta);
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    f.read_to_end(&mut bytes)
        .with_context(|| format!("read {}", path.display()))?;
    let line_end = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |i| i as u64 + 1);
    let record = LogRecord {
        len: bytes.len() as u64,
        hash: blake3::hash(&bytes).to_hex().to_string(),
        line_end,
        stat,
        captured_ns,
    };
    Ok(Some((record, bytes)))
}

/// blake3 (hex) of `bytes`, the form [`LogRecord::hash`] uses.
pub(crate) fn hash_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Read and hash every log under `claims_dir`. Reads every byte; used
/// when there is no stored signal to compare with (first build, or an
/// index built by another binary).
pub fn capture(claims_dir: &Path) -> Result<LogSignal> {
    let mut sig = LogSignal::default();
    for (key, path) in log_sources(claims_dir)? {
        if let Some(h) = hash_log(&path, None)? {
            sig.logs.insert(key, h.record);
        }
    }
    Ok(sig)
}

/// A content digest of the log union: [`LogSignal::digest`] of a fresh
/// [`capture`]. Reads every byte of every log; a diagnostic, not the
/// per-command check (that is [`changes`] against the stored signal).
pub fn current_heads(claims_dir: &Path) -> Result<String> {
    Ok(capture(claims_dir)?.digest())
}

/// Compare the stored per-log signal with the logs under `claims_dir`.
///
/// Logs whose metadata matches a trusted record are not read. Every
/// other log is read once (see the module docs).
pub fn changes(claims_dir: &Path, stored: &LogSignal) -> Result<LogChanges> {
    let mut out = LogChanges::default();
    let mut seen = 0usize;
    for (key, path) in log_sources(claims_dir)? {
        let Some(rec) = stored.logs.get(&key) else {
            if let Some(h) = hash_log(&path, None)? {
                out.logs_read += 1;
                out.current.logs.insert(key.clone(), h.record);
                out.changes.insert(key, LogChange::Added);
            }
            continue;
        };
        seen += 1;

        // Fast path: identical metadata on a trusted record.
        if rec.stat_trusted() {
            match fs::metadata(&path) {
                Ok(m) if FileStat::of(&m) == rec.stat => {
                    out.current.logs.insert(key, rec.clone());
                    continue;
                }
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    out.changes.insert(key, LogChange::Removed);
                    continue;
                }
                Err(e) => return Err(e).with_context(|| format!("stat {}", path.display())),
            }
        }

        // Confirm by content.
        let Some(h) = hash_log(&path, Some(rec.len))? else {
            out.changes.insert(key, LogChange::Removed);
            continue;
        };
        out.logs_read += 1;
        let prefix_same = h.prefix_hash.as_deref() == Some(rec.hash.as_str());
        if prefix_same && h.record.len == rec.len {
            // Unchanged. Keep the fresh record when it improves on the
            // stored one (trusted now, or different metadata).
            if h.record.stat_trusted() {
                out.refreshed.push(key.clone());
                out.current.logs.insert(key, h.record);
            } else {
                out.current.logs.insert(key, rec.clone());
            }
            continue;
        }
        let change = if prefix_same {
            LogChange::Appended {
                prev_len: rec.len,
                prev_line_end: rec.line_end,
            }
        } else {
            LogChange::Rewritten
        };
        out.current.logs.insert(key.clone(), h.record);
        out.changes.insert(key, change);
    }
    if seen < stored.logs.len() {
        for key in stored.logs.keys() {
            if !out.current.logs.contains_key(key) && !out.changes.contains_key(key) {
                out.changes.insert(key.clone(), LogChange::Removed);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::LogWriter;
    use serde_json::json;
    use tempfile::TempDir;

    const A: &str = "user:local:agd";
    const B: &str = "user:local:jkolb";

    fn make_claim(id: &str) -> serde_json::Value {
        json!({
            "@context": "https://nomograph.org/v3/context.jsonld",
            "@id": format!("synthesist:claim/{}", id),
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-29T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd"
        })
    }

    fn log_path(dir: &Path, asserter: &str) -> PathBuf {
        dir.join(crate::log::dir_name_for_asserter(asserter).unwrap())
            .join("log.jsonl")
    }

    fn key(asserter: &str) -> String {
        format!(
            "{}/log.jsonl",
            crate::log::dir_name_for_asserter(asserter).unwrap()
        )
    }

    /// Age every record's capture time so its stat is trusted (as if the
    /// signal had been captured well after the last write).
    fn age(sig: &mut LogSignal) {
        for r in sig.logs.values_mut() {
            r.captured_ns = r.captured_ns.saturating_add(10 * RACY_MARGIN_NS);
        }
    }

    #[test]
    fn current_heads_on_empty_dir_is_stable() {
        let tmp = TempDir::new().unwrap();
        let h1 = current_heads(tmp.path()).unwrap();
        let h2 = current_heads(tmp.path()).unwrap();
        assert_eq!(h1, h2);
    }

    #[test]
    fn current_heads_on_missing_dir_is_stable() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("not-here");
        let h1 = current_heads(&missing).unwrap();
        let h2 = current_heads(&missing).unwrap();
        assert_eq!(h1, h2);
    }

    #[test]
    fn current_heads_changes_when_new_asserter_appears() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        writer.append(A, &make_claim("a")).unwrap();
        let h1 = current_heads(tmp.path()).unwrap();
        writer.append(B, &make_claim("b")).unwrap();
        let h2 = current_heads(tmp.path()).unwrap();
        assert_ne!(h1, h2);
    }

    #[test]
    fn current_heads_is_deterministic_across_calls() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        writer.append(A, &make_claim("d1")).unwrap();
        writer.append(B, &make_claim("d2")).unwrap();
        let h1 = current_heads(tmp.path()).unwrap();
        let h2 = current_heads(tmp.path()).unwrap();
        assert_eq!(h1, h2);
    }

    #[test]
    fn record_encoding_round_trips() {
        let r = LogRecord {
            len: 1234,
            hash: blake3::hash(b"x").to_hex().to_string(),
            line_end: 1200,
            stat: Some(FileStat {
                len: 1234,
                mtime_ns: -5,
                ctime_ns: 1_700_000_000_123_456_789,
                ino: 42,
                dev: 7,
            }),
            captured_ns: 1_700_000_001_000_000_000,
        };
        assert_eq!(LogRecord::decode(&r.encode()), Some(r.clone()));
        let none = LogRecord { stat: None, ..r };
        assert_eq!(LogRecord::decode(&none.encode()), Some(none));
        assert_eq!(LogRecord::decode("garbage"), None);
        assert_eq!(LogRecord::decode("1 1 abc 0 -"), None);
    }

    #[test]
    fn unchanged_logs_report_no_changes() {
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        w.append(B, &make_claim("b")).unwrap();
        let sig = capture(tmp.path()).unwrap();
        let c = changes(tmp.path(), &sig).unwrap();
        assert!(c.is_empty(), "{:?}", c.changes);
        assert_eq!(c.current.digest(), sig.digest());
    }

    #[cfg(unix)]
    #[test]
    fn trusted_unchanged_logs_are_not_read() {
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        w.append(B, &make_claim("b")).unwrap();
        let mut sig = capture(tmp.path()).unwrap();
        // Freshly captured records are racy: confirmed by content.
        assert_eq!(changes(tmp.path(), &sig).unwrap().logs_read, 2);
        age(&mut sig);
        let c = changes(tmp.path(), &sig).unwrap();
        assert!(c.is_empty());
        assert_eq!(c.logs_read, 0, "fast path must not read bytes");
    }

    #[test]
    fn append_is_reported_with_previous_offset() {
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        w.append(B, &make_claim("b")).unwrap();
        let sig = capture(tmp.path()).unwrap();
        let before = sig.logs[&key(A)].clone();
        w.append(A, &make_claim("a2")).unwrap();
        let c = changes(tmp.path(), &sig).unwrap();
        assert_eq!(
            c.appended(),
            vec![(key(A).as_str(), before.len, before.len)]
        );
        assert!(c.added().is_empty() && c.removed().is_empty() && c.rewritten().is_empty());
        assert!(c.current.logs[&key(A)].len > before.len);
    }

    #[test]
    fn added_removed_and_rewritten_are_reported() {
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        w.append(B, &make_claim("b")).unwrap();
        let sig = capture(tmp.path()).unwrap();

        // Rewrite A in place: same length, same line count.
        let pa = log_path(tmp.path(), A);
        let body = fs::read_to_string(&pa).unwrap();
        let edited = body.replace("claim/a", "claim/z");
        assert_eq!(body.len(), edited.len());
        fs::write(&pa, edited).unwrap();
        // Remove B, add C.
        fs::remove_file(log_path(tmp.path(), B)).unwrap();
        w.append("user:local:third", &make_claim("c")).unwrap();

        let c = changes(tmp.path(), &sig).unwrap();
        assert_eq!(c.rewritten(), vec![key(A).as_str()]);
        assert_eq!(c.removed(), vec![key(B).as_str()]);
        assert_eq!(c.added(), vec![key("user:local:third").as_str()]);
        assert!(c.appended().is_empty());
        assert!(!c.current.logs.contains_key(&key(B)));
    }

    #[test]
    fn shrunk_log_is_rewritten() {
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        w.append(A, &make_claim("b")).unwrap();
        let sig = capture(tmp.path()).unwrap();
        let pa = log_path(tmp.path(), A);
        let body = fs::read_to_string(&pa).unwrap();
        let first = body.lines().next().unwrap().to_string() + "\n";
        fs::write(&pa, first).unwrap();
        let c = changes(tmp.path(), &sig).unwrap();
        assert_eq!(c.rewritten(), vec![key(A).as_str()]);
    }

    #[cfg(unix)]
    #[test]
    fn same_size_rewrite_with_restored_mtime_is_noticed() {
        // Rewrite the bytes, then put the old mtime back (what `touch -d`
        // or an archive restore does). The record was trusted, but ctime
        // moved, so the content is hashed and the edit found.
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        let mut sig = capture(tmp.path()).unwrap();
        age(&mut sig);
        let pa = log_path(tmp.path(), A);
        let mtime = fs::metadata(&pa).unwrap().modified().unwrap();
        let body = fs::read_to_string(&pa).unwrap();
        fs::write(&pa, body.replace("claim/a", "claim/q")).unwrap();
        fs::File::options()
            .write(true)
            .open(&pa)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let c = changes(tmp.path(), &sig).unwrap();
        assert_eq!(c.rewritten(), vec![key(A).as_str()]);
    }

    #[test]
    fn identical_bytes_with_new_metadata_are_unchanged_and_refreshed() {
        // A copy (new inode, new ctime) with the same bytes: unchanged.
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        let sig = capture(tmp.path()).unwrap();
        let pa = log_path(tmp.path(), A);
        let body = fs::read(&pa).unwrap();
        fs::remove_file(&pa).unwrap();
        fs::write(&pa, body).unwrap();
        let c = changes(tmp.path(), &sig).unwrap();
        assert!(c.is_empty(), "{:?}", c.changes);
        assert_eq!(c.logs_read, 1);
    }

    #[test]
    fn partial_trailing_line_is_recorded() {
        let tmp = TempDir::new().unwrap();
        let w = LogWriter::new(tmp.path()).unwrap();
        w.append(A, &make_claim("a")).unwrap();
        let pa = log_path(tmp.path(), A);
        let full = fs::read(&pa).unwrap().len() as u64;
        let mut f = fs::File::options().append(true).open(&pa).unwrap();
        std::io::Write::write_all(&mut f, b"{\"partial\":").unwrap();
        drop(f);
        let sig = capture(tmp.path()).unwrap();
        let r = &sig.logs[&key(A)];
        assert_eq!(r.line_end, full);
        assert_eq!(r.len, full + 11);
        // Completing the line is an append resuming at the line start.
        let mut f = fs::File::options().append(true).open(&pa).unwrap();
        std::io::Write::write_all(&mut f, b"1}\n").unwrap();
        drop(f);
        let c = changes(tmp.path(), &sig).unwrap();
        assert_eq!(c.appended(), vec![(key(A).as_str(), full + 11, full)]);
    }

    #[test]
    fn genesis_and_skipped_dirs_follow_the_log_reader() {
        let tmp = TempDir::new().unwrap();
        fs::write(tmp.path().join("genesis.jsonld"), "{}\n").unwrap();
        fs::create_dir_all(tmp.path().join("_view")).unwrap();
        fs::write(tmp.path().join("_view/log.jsonl"), "{}\n").unwrap();
        fs::create_dir_all(tmp.path().join(".hidden")).unwrap();
        fs::write(tmp.path().join(".hidden/log.jsonl"), "{}\n").unwrap();
        fs::create_dir_all(tmp.path().join("empty-asserter")).unwrap();
        let sig = capture(tmp.path()).unwrap();
        let keys: Vec<&str> = sig.logs.keys().map(|k| k.as_str()).collect();
        assert_eq!(keys, vec!["genesis.jsonld"]);
    }
}
