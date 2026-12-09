//! Sharing one on-disk gamma index between concurrent processes.
//!
//! Many short-lived processes (one per CLI command, several agents at
//! once) and the odd long-lived one open the same index. The protocol:
//!
//! - **Readers share.** Every process opens the published index
//!   READ-ONLY (`redb::ReadOnlyDatabase`, redb's default
//!   `ExclusiveWriter` concurrency mode). redb takes SHARED byte-range
//!   locks for a read-only handle, so any number of readers coexist. The
//!   published file is never opened for writing except by the
//!   best-effort refresh below, which only ever *tries* (it never
//!   waits), so a reader waits only for a refresh in progress (a few
//!   milliseconds) or for a foreign process holding the file for writing.
//! - **Rebuilds are serialised by a lock file**, `<index>.lock`, held
//!   with an exclusive `flock` (`filelock`). A rebuild writes a fresh
//!   temp file and renames it over the index (`gamma_file`), so it never
//!   needs the old file's lock and never disturbs readers of the old
//!   file: they keep their inode.
//! - **Every handle that is served has been checked against the logs
//!   after this call started** (or was built from a signal captured after
//!   it started), so a command never answers from an index older than
//!   the logs it could see when it started.
//! - **No thundering herd.** A process that finds the index stale takes
//!   a stat-only snapshot of the log lengths, waits for the rebuild lock,
//!   and then re-checks: if a rebuild that finished while it waited
//!   already covers its snapshot, it reuses that index instead of
//!   rebuilding again.
//! - **Waits are bounded.** Waiting for the rebuild lock fails only after
//!   [`DEFAULT_WAIT`] (or `NOMOGRAPH_INDEX_WAIT_MS`) with no progress:
//!   the deadline restarts whenever the lock changes hands, so a queue of
//!   rebuilds never times out a waiter that is making progress. Waiting
//!   for a read-only open fails after the same limit. The error names
//!   what is held and by whom.
//!
//! Lock order: the rebuild lock, then (only to re-check or to refresh)
//! the index's redb lock. A holder of the rebuild lock never waits on a
//! redb lock that a waiter for the rebuild lock could hold: shared
//! readers never block a shared re-check, and the refresh only tries.
//!
//! `NOMOGRAPH_INDEX_TRACE=1` prints one stderr line per rebuild, reuse
//! and refresh (`nomograph-index: <event> ...`), for tests and
//! diagnostics.
//!
//! Unix only for the rebuild lock: on targets without `flock` (or
//! filesystems that refuse it) rebuilds are not serialised, which costs
//! duplicate rebuilds but never correctness.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use redb::{Database, DatabaseError, ReadOnlyDatabase, ReadableDatabase, StorageError};

use crate::filelock;
use crate::gamma::{self, RebuildStats};
use crate::gamma_file;
use crate::heads::{self, LogChange, LogSignal};

/// Default bound on any wait (see the module docs).
pub(crate) const DEFAULT_WAIT: Duration = Duration::from_secs(30);

/// Environment variable overriding [`DEFAULT_WAIT`], in milliseconds.
pub(crate) const WAIT_ENV: &str = "NOMOGRAPH_INDEX_WAIT_MS";

/// Environment variable enabling the stderr trace lines.
pub(crate) const TRACE_ENV: &str = "NOMOGRAPH_INDEX_TRACE";

/// Longest single sleep between polls.
const MAX_POLL: Duration = Duration::from_millis(25);

/// The configured wait bound.
fn wait_limit() -> Duration {
    std::env::var(WAIT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_WAIT)
}

/// Emit one trace line when `NOMOGRAPH_INDEX_TRACE` is set.
fn trace(event: &str, detail: &str) {
    if std::env::var(TRACE_ENV).is_ok_and(|v| !v.is_empty() && v != "0") {
        eprintln!(
            "nomograph-index: {event} pid={} {detail}",
            std::process::id()
        );
    }
}

/// Exponential poll interval, 1 ms doubling to [`MAX_POLL`], with a
/// little per-process jitter so pollers do not move in lockstep.
struct Backoff(Duration);

impl Backoff {
    fn new() -> Self {
        Self(Duration::from_millis(1))
    }
    fn sleep(&mut self) {
        let jitter = Duration::from_micros(u64::from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos() % 1000)
                .unwrap_or(0),
        ));
        std::thread::sleep(self.0 + jitter);
        self.0 = (self.0 * 2).min(MAX_POLL);
    }
}

/// Path of the rebuild lock file of `index_path` (`<index>.lock`).
pub(crate) fn lock_path(index_path: &Path) -> PathBuf {
    let mut name = index_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".lock");
    index_path.with_file_name(name)
}

/// The exclusive rebuild lock. Released on drop (closing the handle
/// releases the `flock`; a crashed holder's lock is released by the
/// kernel).
pub(crate) struct RebuildLock {
    _file: Option<File>,
}

impl RebuildLock {
    fn open_file(index_path: &Path) -> Result<(PathBuf, File)> {
        let path = lock_path(index_path);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open gamma index rebuild lock {}", path.display()))?;
        Ok((path, file))
    }

    /// Record who holds the lock, for waiters' progress detection and
    /// error messages. Best effort.
    fn stamp(file: &mut File) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let token = format!("pid {} since {now}\n", std::process::id());
        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = file.write_all(token.as_bytes());
    }

    /// Wait for the rebuild lock. Fails after the wait bound passes with
    /// no change of holder.
    pub(crate) fn acquire(index_path: &Path, limit: Duration) -> Result<Self> {
        let (path, mut file) = Self::open_file(index_path)?;
        let mut deadline = Instant::now() + limit;
        let mut holder = String::new();
        let mut backoff = Backoff::new();
        loop {
            match filelock::try_lock_exclusive(&file) {
                Ok(true) => {
                    Self::stamp(&mut file);
                    return Ok(Self { _file: Some(file) });
                }
                Ok(false) => {}
                Err(e) if filelock::is_unsupported(&e) => return Ok(Self { _file: None }),
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("lock gamma index rebuild lock {}", path.display())
                    });
                }
            }
            let now_holder = fs::read_to_string(&path)
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if now_holder != holder {
                // The lock changed hands: progress. Restart the clock.
                holder = now_holder;
                deadline = Instant::now() + limit;
            }
            if Instant::now() >= deadline {
                return Err(anyhow!(
                    "timed out after {} ms waiting for the gamma index rebuild lock {} (held by {} with no progress); another process is rebuilding the index or is stuck: retry, or raise {WAIT_ENV}",
                    limit.as_millis(),
                    path.display(),
                    if holder.is_empty() {
                        "an unknown process"
                    } else {
                        holder.as_str()
                    },
                ));
            }
            backoff.sleep();
        }
    }

    /// Take the rebuild lock only if it is free right now.
    pub(crate) fn try_acquire(index_path: &Path) -> Result<Option<Self>> {
        let (_, mut file) = Self::open_file(index_path)?;
        match filelock::try_lock_exclusive(&file) {
            Ok(true) => {
                Self::stamp(&mut file);
                Ok(Some(Self { _file: Some(file) }))
            }
            Ok(false) => Ok(None),
            Err(e) if filelock::is_unsupported(&e) => Ok(Some(Self { _file: None })),
            Err(e) => Err(e).context("try gamma index rebuild lock"),
        }
    }
}

/// Outcome of opening the published index read-only.
pub(crate) enum Opened {
    /// A shared read-only handle.
    Db(ReadOnlyDatabase),
    /// No index file.
    Missing,
    /// A file that cannot be served (not closed cleanly, other format,
    /// corrupt, other lock protocol): rebuild it.
    Unusable,
}

/// Open `index_path` read-only, waiting (bounded) while another process
/// holds it for writing.
pub(crate) fn open_read_only(index_path: &Path, limit: Duration) -> Result<Opened> {
    let start = Instant::now();
    let mut backoff = Backoff::new();
    loop {
        match redb::Builder::new().open_read_only(index_path) {
            Ok(db) => return Ok(Opened::Db(db)),
            Err(DatabaseError::Storage(StorageError::Io(e))) if e.kind() == ErrorKind::NotFound => {
                return Ok(Opened::Missing);
            }
            Err(DatabaseError::DatabaseAlreadyOpen) => {
                if start.elapsed() >= limit {
                    return Err(anyhow!(
                        "timed out after {} ms waiting to open gamma index {}: another process holds it open for writing; retry, or raise {WAIT_ENV}",
                        limit.as_millis(),
                        index_path.display(),
                    ));
                }
                backoff.sleep();
            }
            // Anything else (not a redb file, not closed cleanly, an
            // older file format, another redb lock protocol, unreadable):
            // the index is a cache, so rebuild it. If the rebuild cannot
            // work either, it reports its own error.
            Err(_) => return Ok(Opened::Unusable),
        }
    }
}

/// Whether the index `db` is current with the logs now.
enum Check {
    /// Current. When some unchanged logs had to be re-read to prove it,
    /// carries what a refresh needs: the stored signal, the current
    /// records and the keys to refresh.
    Current(Option<(LogSignal, LogSignal, Vec<String>)>),
    Stale,
}

fn check(db: &ReadOnlyDatabase, claims_dir: &Path) -> Result<Check> {
    let Some(stored) = gamma::stored_signal_in(&db.begin_read().context("begin gamma read txn")?)?
    else {
        return Ok(Check::Stale);
    };
    let ch = heads::changes(claims_dir, &stored).context("compare logs with stored signal")?;
    if !ch.is_empty() {
        return Ok(Check::Stale);
    }
    if ch.refreshed.is_empty() {
        return Ok(Check::Current(None));
    }
    Ok(Check::Current(Some((stored, ch.current, ch.refreshed))))
}

/// Log lengths by relative path, from `stat` only.
fn log_lengths(claims_dir: &Path) -> Result<BTreeMap<String, u64>> {
    let mut out = BTreeMap::new();
    for (key, path) in heads::log_sources(claims_dir)? {
        match fs::metadata(&path) {
            Ok(m) if m.is_file() => {
                out.insert(key, m.len());
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("stat {}", path.display())),
        }
    }
    Ok(out)
}

/// True when `db` holds at least every log byte in `snapshot` (log
/// lengths observed after this call started) and nothing the logs no
/// longer hold: every log is unchanged or a pure append of what the
/// index recorded, with the recorded length at least the snapshot's.
fn covers(
    db: &ReadOnlyDatabase,
    claims_dir: &Path,
    snapshot: &BTreeMap<String, u64>,
) -> Result<bool> {
    let Some(stored) = gamma::stored_signal_in(&db.begin_read().context("begin gamma read txn")?)?
    else {
        return Ok(false);
    };
    let ch = heads::changes(claims_dir, &stored).context("compare logs with stored signal")?;
    for (key, change) in &ch.changes {
        let ok = match change {
            LogChange::Added => !snapshot.contains_key(key),
            LogChange::Removed | LogChange::Rewritten => false,
            LogChange::Appended { prev_len, .. } => {
                snapshot.get(key).is_none_or(|len| *prev_len >= *len)
            }
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Best effort: write refreshed per-log records into the published
/// index so later checks take the metadata fast path again.
///
/// Never waits: it needs the rebuild lock and an exclusive redb open,
/// and gives up if either is busy (another reader holding the index is
/// enough). Writes only if the file is still the index that was checked.
fn try_refresh(index_path: &Path, stored: &LogSignal, current: &LogSignal, keys: &[String]) {
    let Ok(Some(_lock)) = RebuildLock::try_acquire(index_path) else {
        return;
    };
    let Ok(db) = Database::builder().open(index_path) else {
        return;
    };
    let same = matches!(
        db.begin_read().map_err(anyhow::Error::from).and_then(|r| gamma::stored_signal_in(&r)),
        Ok(Some(ref s)) if s == stored
    );
    if same && gamma::store_records(&db, current, keys).is_ok() {
        trace("refresh", &format!("logs={}", keys.len()));
    }
}

/// Bring the on-disk index at `index_path` current with the logs under
/// `claims_dir` and return a shared read-only handle on it, plus the
/// rebuild stats when this call rebuilt it.
pub(crate) fn open_current(
    index_path: &Path,
    claims_dir: &Path,
) -> Result<(ReadOnlyDatabase, Option<RebuildStats>)> {
    open_current_with(index_path, claims_dir, wait_limit())
}

/// [`open_current`] with an explicit wait bound.
fn open_current_with(
    index_path: &Path,
    claims_dir: &Path,
    limit: Duration,
) -> Result<(ReadOnlyDatabase, Option<RebuildStats>)> {
    // Fast path: no lock but the shared one.
    let mut may_refresh = true;
    loop {
        let Opened::Db(db) = open_read_only(index_path, limit)? else {
            break;
        };
        match check(&db, claims_dir)? {
            Check::Current(Some((stored, current, keys))) if may_refresh => {
                // Our own handle would make the exclusive open fail.
                drop(db);
                may_refresh = false;
                try_refresh(index_path, &stored, &current, &keys);
                // Reopen and check again: the file may have changed.
            }
            Check::Current(_) => return Ok((db, None)),
            Check::Stale => break,
        }
    }

    // Slow path: serialise on the rebuild lock, then re-check.
    let snapshot = log_lengths(claims_dir)?;
    let waited = Instant::now();
    let lock = RebuildLock::acquire(index_path, limit)?;
    if let Opened::Db(db) = open_read_only(index_path, limit)?
        && covers(&db, claims_dir, &snapshot)?
    {
        trace(
            "reuse",
            &format!("waited_ms={}", waited.elapsed().as_millis()),
        );
        return Ok((db, None));
    }
    let t = Instant::now();
    let signal = heads::capture(claims_dir).context("capture log signal")?;
    let (db, stats) =
        gamma_file::build_and_publish(index_path, |db| gamma::fill(db, claims_dir, &signal))?;
    trace(
        "rebuild",
        &format!(
            "waited_ms={} build_ms={} claims={}",
            t.duration_since(waited).as_millis(),
            t.elapsed().as_millis(),
            stats.claims_loaded
        ),
    );
    drop(lock);
    Ok((db, Some(stats)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_path_appends_suffix() {
        assert_eq!(
            lock_path(Path::new("/x/claims/_index.gamma")),
            PathBuf::from("/x/claims/_index.gamma.lock")
        );
    }

    use crate::log::LogWriter;
    use serde_json::json;
    use tempfile::TempDir;

    const A: &str = "user:local:agd";

    fn claim(id: &str) -> serde_json::Value {
        json!({
            "@context": "https://nomograph.org/v3/context.jsonld",
            "@id": format!("synthesist:claim/{id}"),
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-29T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd"
        })
    }

    fn count(db: &ReadOnlyDatabase) -> u64 {
        use redb::ReadableTableMetadata;
        let r = db.begin_read().unwrap();
        r.open_table(redb::TableDefinition::<&str, &str>::new("docs"))
            .unwrap()
            .len()
            .unwrap()
    }

    const SHORT: Duration = Duration::from_millis(150);
    const LONG: Duration = Duration::from_secs(20);

    #[cfg(unix)]
    #[test]
    fn rebuild_lock_wait_times_out_naming_the_holder() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_index.gamma");
        let _held = RebuildLock::acquire(&index, LONG).unwrap();
        let t = Instant::now();
        let err = RebuildLock::acquire(&index, SHORT)
            .err()
            .expect("second acquire must time out")
            .to_string();
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        let holder = format!("pid {}", std::process::id());
        assert!(
            err.contains("timed out") && err.contains("rebuild lock") && err.contains(&holder),
            "{err}"
        );
        assert!(RebuildLock::try_acquire(&index).unwrap().is_none());
    }

    #[test]
    fn read_only_open_times_out_while_held_for_writing() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_index.gamma");
        let writer = Database::create(&index).unwrap();
        let err = match open_read_only(&index, SHORT) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("read-only open succeeded beside a writer"),
        };
        assert!(
            err.contains("timed out") && err.contains("open for writing"),
            "{err}"
        );
        drop(writer);
        assert!(matches!(
            open_read_only(&index, SHORT).unwrap(),
            Opened::Db(_)
        ));
    }

    #[test]
    fn read_only_open_waits_for_a_brief_writer() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_index.gamma");
        let writer = Database::create(&index).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(writer);
        });
        assert!(matches!(
            open_read_only(&index, LONG).unwrap(),
            Opened::Db(_)
        ));
        release.join().unwrap();
    }

    #[test]
    fn readers_share_and_a_rebuild_does_not_need_their_lock() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path();
        let index = claims.join("_index.gamma");
        let w = LogWriter::new(claims).unwrap();
        w.append(A, &claim("a")).unwrap();
        let (r1, built) = open_current_with(&index, claims, LONG).unwrap();
        assert!(built.is_some());
        let (r2, built) = open_current_with(&index, claims, LONG).unwrap();
        assert!(built.is_none(), "a current index was rebuilt");
        // Both shared handles are open; a write makes the index stale
        // and the next open rebuilds past them.
        w.append(A, &claim("b")).unwrap();
        let (r3, built) = open_current_with(&index, claims, LONG).unwrap();
        assert!(built.is_some());
        assert_eq!((count(&r1), count(&r2), count(&r3)), (1, 1, 2));
    }

    #[test]
    fn waiter_reuses_a_rebuild_that_covers_its_snapshot() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path().to_path_buf();
        let index = claims.join("_index.gamma");
        LogWriter::new(&claims)
            .unwrap()
            .append(A, &claim("a"))
            .unwrap();
        // Hold the rebuild lock; the waiter finds no index and waits.
        let lock = RebuildLock::acquire(&index, LONG).unwrap();
        let waiter = {
            let (claims, index) = (claims.clone(), index.clone());
            std::thread::spawn(move || open_current_with(&index, &claims, LONG).unwrap())
        };
        std::thread::sleep(Duration::from_millis(100));
        let signal = heads::capture(&claims).unwrap();
        drop(
            gamma_file::build_and_publish(&index, |db| gamma::fill(db, &claims, &signal)).unwrap(),
        );
        drop(lock);
        let (db, built) = waiter.join().unwrap();
        assert!(built.is_none(), "the waiter rebuilt instead of reusing");
        assert_eq!(count(&db), 1);
    }

    #[test]
    fn waiter_rebuilds_when_the_finished_rebuild_is_older_than_its_snapshot() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path().to_path_buf();
        let index = claims.join("_index.gamma");
        let w = LogWriter::new(&claims).unwrap();
        w.append(A, &claim("a")).unwrap();
        let lock = RebuildLock::acquire(&index, LONG).unwrap();
        // The holder's signal predates a write the waiter will see.
        let signal = heads::capture(&claims).unwrap();
        w.append(A, &claim("b")).unwrap();
        let waiter = {
            let (claims, index) = (claims.clone(), index.clone());
            std::thread::spawn(move || open_current_with(&index, &claims, LONG).unwrap())
        };
        std::thread::sleep(Duration::from_millis(100));
        drop(
            gamma_file::build_and_publish(&index, |db| gamma::fill(db, &claims, &signal)).unwrap(),
        );
        drop(lock);
        let (db, built) = waiter.join().unwrap();
        assert!(
            built.is_some(),
            "the waiter reused an index older than its snapshot"
        );
        assert_eq!(count(&db), 2);
    }

    #[test]
    fn unusable_index_is_rebuilt() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path();
        let index = claims.join("_index.gamma");
        LogWriter::new(claims)
            .unwrap()
            .append(A, &claim("a"))
            .unwrap();
        fs::write(&index, b"not a redb file").unwrap();
        let (db, built) = open_current_with(&index, claims, LONG).unwrap();
        assert!(built.is_some());
        assert_eq!(count(&db), 1);
    }
}
