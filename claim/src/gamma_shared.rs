//! Sharing one on-disk gamma index between concurrent processes.
//!
//! Many short-lived processes (one per CLI command, several agents at
//! once) and the odd long-lived one open the same index. The protocol:
//!
//! - **Readers share.** Every process opens the published index
//!   READ-ONLY in redb's `SingleWriter` concurrency mode
//!   (`gamma_file::shared_builder`): shared byte-range locks, so any
//!   number of readers coexist, and each read transaction pins the
//!   commit it started on while the next one sees the latest commit.
//!   Where the filesystem has no byte-range locks the open falls back
//!   to redb's default exclusive mode and the index is never written in
//!   place.
//! - **Rebuilds and updates are serialised by a lock file**,
//!   `<index>.lock`, held with an exclusive `flock` (`filelock`).
//! - **A rebuild** (a log removed or rewritten, or no usable index)
//!   writes a fresh temp file and renames it over the index
//!   (`gamma_file`), so it never needs the old file's lock and never
//!   disturbs readers of the old file: they keep their inode.
//! - **An update** (logs only appended to or added) indexes just the
//!   new lines (`gamma_ingest`): on a copy published by rename when the
//!   index is small ([`COPY_MAX_BYTES`]), otherwise IN PLACE in one
//!   `SingleWriter` write transaction on the published file. redb's
//!   two-phase commit makes the new commit visible to other processes
//!   only once it is complete and durable; their open read transactions
//!   keep their snapshot (`Gamma` pins one per handle). Either way the
//!   index equals what a full rebuild would produce.
//! - **Crashes.** A rebuild or copy that dies leaves a temp file (swept
//!   later) and the published index untouched. An in-place update that
//!   dies before its commit is durable leaves the previous commit; the
//!   file is then marked unclean with no live writer, which every later
//!   open reports (`RepairAborted`), so the next process rebuilds it.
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
//! Lock order: the rebuild lock, then the index's redb locks (the
//! writer slot only to update or refresh, which never wait for it). A
//! holder of the rebuild lock never waits on a redb lock that a waiter
//! for the rebuild lock could hold: readers in the shared mode never
//! block the writer, and a foreign exclusive holder makes the update
//! fall back to a rebuild by rename.
//!
//! `NOMOGRAPH_INDEX_TRACE=1` prints one stderr line per rebuild,
//! update, reuse and refresh (`nomograph-index: <event> ...`), for tests
//! and diagnostics. `NOMOGRAPH_INDEX_COPY_MAX` (bytes) overrides the
//! copy/in-place threshold (`0`: always in place).
//!
//! Unix only for the rebuild lock: on targets without `flock` (or
//! filesystems that refuse it) rebuilds are not serialised, which costs
//! duplicate rebuilds but never correctness. In-place updates need
//! redb's byte-range locks (OFD locks on Linux and macOS, `LockFileEx`
//! on Windows); elsewhere redb refuses the shared mode, readers open
//! exclusively, and updates go through a copy. Without `flock` two
//! in-place writers would be refused by redb's writer slot (the second
//! falls back to a rebuild).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use redb::{DatabaseError, ReadOnlyDatabase, ReadableDatabase, StorageError};

use crate::filelock;
use crate::gamma::{self, RebuildStats};
use crate::gamma_file;
use crate::gamma_ingest;
use crate::heads::{self, LogChange, LogChanges, LogSignal};

/// Default bound on any wait (see the module docs).
pub(crate) const DEFAULT_WAIT: Duration = Duration::from_secs(30);

/// Environment variable overriding [`DEFAULT_WAIT`], in milliseconds.
pub(crate) const WAIT_ENV: &str = "NOMOGRAPH_INDEX_WAIT_MS";

/// Environment variable enabling the stderr trace lines.
pub(crate) const TRACE_ENV: &str = "NOMOGRAPH_INDEX_TRACE";

/// Environment variable overriding [`COPY_MAX_BYTES`] (bytes): `0`
/// updates every index in place.
pub(crate) const COPY_MAX_ENV: &str = "NOMOGRAPH_INDEX_COPY_MAX";

/// The configured copy/in-place threshold.
fn copy_max() -> u64 {
    std::env::var(COPY_MAX_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(COPY_MAX_BYTES)
}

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
    /// A read-only handle, and whether it is in the shared mode (see
    /// `gamma_file::shared_builder`): only then is an in-place update
    /// possible.
    Db(ReadOnlyDatabase, bool),
    /// No index file.
    Missing,
    /// A file that cannot be served (not closed cleanly, other format,
    /// corrupt, other lock protocol): rebuild it.
    Unusable,
}

/// Open `index_path` read-only, waiting (bounded) while another process
/// holds it for writing in a mode that excludes readers (only a foreign
/// or older binary does: this crate's updater shares the file).
pub(crate) fn open_read_only(index_path: &Path, limit: Duration) -> Result<Opened> {
    let start = Instant::now();
    let mut backoff = Backoff::new();
    loop {
        let file = match File::open(index_path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Opened::Missing),
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("open gamma index {}", index_path.display()));
            }
        };
        match gamma_file::open_read_only_file(file) {
            Ok((db, shared)) => return Ok(Opened::Db(db, shared)),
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
    // A refresh is a durable write to the index (several fsyncs);
    // re-reading a few small logs on each check is cheaper.
    let reread: u64 = ch
        .refreshed
        .iter()
        .filter_map(|k| ch.current.logs.get(k))
        .map(|r| r.len)
        .sum();
    if reread < REFRESH_MIN_BYTES {
        return Ok(Check::Current(None));
    }
    Ok(Check::Current(Some((stored, ch.current, ch.refreshed))))
}

/// Refresh stored records only when the logs a check had to re-read
/// add up to at least this many bytes (see [`check`]).
const REFRESH_MIN_BYTES: u64 = 1 << 20;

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

/// True when an index whose stored signal compares to the logs as `ch`
/// holds at least every log byte in `snapshot` (log lengths observed
/// after this call started) and nothing the logs no longer hold: every
/// log is unchanged or a pure append of what the index recorded, with
/// the recorded length at least the snapshot's.
fn covers(ch: &LogChanges, snapshot: &BTreeMap<String, u64>) -> bool {
    ch.changes.iter().all(|(key, change)| match change {
        LogChange::Added => !snapshot.contains_key(key),
        LogChange::Removed | LogChange::Rewritten => false,
        LogChange::Appended { prev_len, .. } => {
            snapshot.get(key).is_none_or(|len| *prev_len >= *len)
        }
    })
}

/// Why an update did not run (the caller rebuilds in full).
#[derive(Debug)]
enum NoUpdate {
    /// A log was removed or rewritten, or changed again under the
    /// update (see `gamma_ingest`).
    NotAppend,
    /// Another process holds the index in a mode that excludes a writer
    /// (an older binary, or a foreign tool).
    Busy,
}

/// Indexes up to this size are updated on a copy, larger ones in place.
///
/// An in-place update costs a fixed ~7 `fsync`s (redb's writer open,
/// its two-phase commit, and the clean close that records the allocator
/// state); a copy costs one read and one write of the file through the
/// page cache plus one `fsync`. Measured on btrfs/NVMe (fsync ~5 ms):
/// in place ~36 ms at any size; a copy ~7 ms at 5 MB, ~100 ms at
/// 285 MB. The crossover is near 100 MB; below a quarter of it the copy
/// wins by a margin that survives a slower disk.
const COPY_MAX_BYTES: u64 = 24 << 20;

/// How an update reached the published index.
#[derive(Debug, Clone, Copy)]
enum Method {
    /// One `SingleWriter` write transaction on the published file.
    InPlace,
    /// A copy, updated and published by rename.
    Copy,
}

/// Under the rebuild lock: bring the published index current by
/// indexing only the lines appended since its stored signal `stored`
/// (`ch` is the change set against it). On success the index holds
/// exactly what a full rebuild would (see `gamma_ingest`).
///
/// Small indexes, and every index when readers are not in the shared
/// mode (`shared` false: no byte-range locks), are updated on a copy
/// published by rename, and the handle on the copy is returned. Larger
/// ones are updated IN PLACE: one redb `SingleWriter` write transaction
/// on the published file. Read-only handles in other processes keep
/// reading the commit they started their read transaction on and see
/// this one from their next read transaction; redb's two-phase commit
/// makes the new commit visible only once it is complete and durable.
/// Then no handle is returned: the caller's shared handle follows.
#[allow(clippy::type_complexity)]
fn try_update(
    index_path: &Path,
    claims_dir: &Path,
    shared: bool,
    stored: &LogSignal,
    ch: &LogChanges,
    copy_max: u64,
) -> Result<std::result::Result<(Option<ReadOnlyDatabase>, RebuildStats, Method), NoUpdate>> {
    if !gamma_ingest::appends_only(ch) {
        return Ok(Err(NoUpdate::NotAppend));
    }
    let size = fs::metadata(index_path)
        .with_context(|| format!("stat {}", index_path.display()))?
        .len();
    if !shared || size <= copy_max {
        let out = gamma_file::copy_and_publish(index_path, |w| {
            gamma_ingest::apply(w, claims_dir, stored, ch)
        })?;
        return Ok(match out {
            Some((db, stats)) => Ok((Some(db), stats, Method::Copy)),
            None => Err(NoUpdate::NotAppend),
        });
    }
    let db = match gamma_file::shared_builder().open(index_path) {
        Ok(db) => db,
        Err(DatabaseError::DatabaseAlreadyOpen) => return Ok(Err(NoUpdate::Busy)),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("open gamma index {} for update", index_path.display()));
        }
    };
    let stats = gamma_ingest::apply(&db, claims_dir, stored, ch)?;
    // Close now: redb records a clean shutdown and frees the writer
    // slot before the rebuild lock is released.
    db.close()
        .with_context(|| format!("close gamma index {}", index_path.display()))?;
    Ok(stats
        .map(|s| (None, s, Method::InPlace))
        .ok_or(NoUpdate::NotAppend))
}

/// Best effort: write refreshed per-log records into the published
/// index so later checks take the metadata fast path again.
///
/// Never waits: it needs the rebuild lock and the index's writer slot
/// and gives up if either is busy. Writes only if the file is still the
/// index that was checked.
fn try_refresh(index_path: &Path, stored: &LogSignal, current: &LogSignal, keys: &[String]) {
    let Ok(Some(_lock)) = RebuildLock::try_acquire(index_path) else {
        return;
    };
    let Ok(db) = gamma_file::shared_builder().open(index_path) else {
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
    open_current_with(index_path, claims_dir, wait_limit(), copy_max())
}

/// [`open_current`] with an explicit wait bound and copy threshold.
fn open_current_with(
    index_path: &Path,
    claims_dir: &Path,
    limit: Duration,
    copy_max: u64,
) -> Result<(ReadOnlyDatabase, Option<RebuildStats>)> {
    // Fast path: no lock but the shared one.
    let mut may_refresh = true;
    loop {
        let Opened::Db(db, _) = open_read_only(index_path, limit)? else {
            break;
        };
        match check(&db, claims_dir)? {
            Check::Current(Some((stored, current, keys))) if may_refresh => {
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
    let t = Instant::now();
    if let Opened::Db(db, shared) = open_read_only(index_path, limit)?
        && let Some(stored) =
            gamma::stored_signal_in(&db.begin_read().context("begin gamma read txn")?)?
    {
        let ch = heads::changes(claims_dir, &stored).context("compare logs with stored signal")?;
        if covers(&ch, &snapshot) {
            trace(
                "reuse",
                &format!("waited_ms={}", waited.elapsed().as_millis()),
            );
            return Ok((db, None));
        }
        match try_update(index_path, claims_dir, shared, &stored, &ch, copy_max) {
            Ok(Ok((copy, stats, method))) => {
                trace(
                    "update",
                    &format!(
                        "waited_ms={} build_ms={} logs={} claims={} method={method:?}",
                        t.duration_since(waited).as_millis(),
                        t.elapsed().as_millis(),
                        ch.changes.len(),
                        stats.claims_loaded,
                    ),
                );
                drop(lock);
                // In place, `db` is in the shared mode: its next read
                // transaction sees the update. A copy has its own handle.
                return Ok((copy.unwrap_or(db), Some(stats)));
            }
            Ok(Err(why)) => trace("update-skipped", &format!("reason={why:?}")),
            // An update that fails for any other reason (an I/O error)
            // falls back to the full rebuild, which reports its own
            // error if it cannot work either.
            Err(e) => trace("update-failed", &format!("error={e:#}")),
        }
    }
    let (db, stats) =
        gamma_file::build_and_publish(index_path, |db| gamma_ingest::fill(db, claims_dir))?;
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
            lock_path(Path::new("/x/claims/_view2.gamma")),
            PathBuf::from("/x/claims/_view2.gamma.lock")
        );
    }

    use crate::log::LogWriter;
    use redb::Database;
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
    /// The production threshold: test indexes are small, so a copy.
    const COPY: u64 = COPY_MAX_BYTES;
    /// Every update in place.
    const IN_PLACE: u64 = 0;

    #[cfg(unix)]
    #[test]
    fn rebuild_lock_wait_times_out_naming_the_holder() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_view2.gamma");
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
        let index = tmp.path().join("_view2.gamma");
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
            Opened::Db(..)
        ));
    }

    #[test]
    fn read_only_open_waits_for_a_brief_writer() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_view2.gamma");
        let writer = Database::create(&index).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(writer);
        });
        assert!(matches!(
            open_read_only(&index, LONG).unwrap(),
            Opened::Db(..)
        ));
        release.join().unwrap();
    }

    /// Two readers share the index (one in a read transaction) while a
    /// write makes it stale; the next open updates it past them, in
    /// place (open handles follow, the transaction keeps its snapshot)
    /// or on a copy (open handles keep the old file).
    fn readers_share_and_an_update_does_not_need_their_lock(copy_max: u64) {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path();
        let index = claims.join("_view2.gamma");
        let w = LogWriter::new(claims).unwrap();
        w.append(A, &claim("a")).unwrap();
        let (r1, built) = open_current_with(&index, claims, LONG, copy_max).unwrap();
        assert!(built.is_some());
        let (r2, built) = open_current_with(&index, claims, LONG, copy_max).unwrap();
        assert!(built.is_none(), "a current index was rebuilt");
        let held = r1.begin_read().unwrap();
        w.append(A, &claim("b")).unwrap();
        let (r3, built) = open_current_with(&index, claims, LONG, copy_max).unwrap();
        assert_eq!(built.unwrap().claims_loaded, 1, "not an update");
        let old = if copy_max == IN_PLACE { 2 } else { 1 };
        assert_eq!((count(&r1), count(&r2), count(&r3)), (old, old, 2));
        use redb::ReadableTableMetadata;
        let docs = held
            .open_table(redb::TableDefinition::<&str, &str>::new("docs"))
            .unwrap();
        assert_eq!(docs.len().unwrap(), 1);
        // Both methods leave the file a fresh reader opens current.
        let (r4, built) = open_current_with(&index, claims, LONG, copy_max).unwrap();
        assert!(built.is_none());
        assert_eq!(count(&r4), 2);
    }

    #[test]
    fn readers_share_an_update_in_place() {
        readers_share_and_an_update_does_not_need_their_lock(IN_PLACE);
    }

    #[test]
    fn readers_share_an_update_on_a_copy() {
        readers_share_and_an_update_does_not_need_their_lock(COPY);
    }

    #[test]
    fn waiter_reuses_a_rebuild_that_covers_its_snapshot() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path().to_path_buf();
        let index = claims.join("_view2.gamma");
        LogWriter::new(&claims)
            .unwrap()
            .append(A, &claim("a"))
            .unwrap();
        // Hold the rebuild lock; the waiter finds no index and waits.
        let lock = RebuildLock::acquire(&index, LONG).unwrap();
        let waiter = {
            let (claims, index) = (claims.clone(), index.clone());
            std::thread::spawn(move || open_current_with(&index, &claims, LONG, COPY).unwrap())
        };
        std::thread::sleep(Duration::from_millis(100));
        drop(
            gamma_file::build_and_publish(&index, |db| gamma_ingest::fill(db, &claims)).unwrap(),
        );
        drop(lock);
        let (db, built) = waiter.join().unwrap();
        assert!(built.is_none(), "the waiter rebuilt instead of reusing");
        assert_eq!(count(&db), 1);
    }

    /// Copy the asserter logs of `from` into a new temp dir: the claims
    /// directory as it was at this moment.
    fn frozen_copy(from: &Path) -> TempDir {
        let out = TempDir::new().unwrap();
        for (key, path) in heads::log_sources(from).unwrap() {
            let dst = out.path().join(&key);
            fs::create_dir_all(dst.parent().unwrap()).unwrap();
            fs::copy(path, dst).unwrap();
        }
        out
    }

    #[test]
    fn waiter_updates_when_the_finished_rebuild_is_older_than_its_snapshot() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path().to_path_buf();
        let index = claims.join("_view2.gamma");
        let w = LogWriter::new(&claims).unwrap();
        w.append(A, &claim("a")).unwrap();
        let lock = RebuildLock::acquire(&index, LONG).unwrap();
        // The holder builds from the logs as they were before a write
        // the waiter will see.
        let before = frozen_copy(&claims);
        w.append(A, &claim("b")).unwrap();
        let waiter = {
            let (claims, index) = (claims.clone(), index.clone());
            std::thread::spawn(move || open_current_with(&index, &claims, LONG, COPY).unwrap())
        };
        std::thread::sleep(Duration::from_millis(100));
        drop(
            gamma_file::build_and_publish(&index, |db| gamma_ingest::fill(db, before.path()))
                .unwrap(),
        );
        drop(lock);
        let (db, built) = waiter.join().unwrap();
        let stats = built.expect("the waiter reused an index older than its snapshot");
        assert_eq!(stats.claims_loaded, 1, "the waiter rebuilt instead of updating");
        assert_eq!(count(&db), 2);
    }

    #[test]
    fn appends_are_indexed_by_an_update_past_open_readers() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path();
        let index = claims.join("_view2.gamma");
        let w = LogWriter::new(claims).unwrap();
        w.append(A, &claim("a")).unwrap();
        w.append("user:local:other", &claim("x")).unwrap();
        let (r1, built) = open_current_with(&index, claims, LONG, COPY).unwrap();
        assert_eq!(built.unwrap().claims_loaded, 2);
        // An append and a new log: an update indexes just those lines.
        w.append(A, &claim("b")).unwrap();
        w.append("user:local:third", &claim("c")).unwrap();
        let (r2, built) = open_current_with(&index, claims, LONG, IN_PLACE).unwrap();
        assert_eq!(built.unwrap().claims_loaded, 2);
        assert_eq!((count(&r1), count(&r2)), (4, 4));
        // A rewritten log is a full rebuild, published by rename: open
        // handles keep the old file.
        let pa = claims
            .join(crate::log::dir_name_for_asserter(A).unwrap())
            .join("log.jsonl");
        let body = fs::read_to_string(&pa).unwrap();
        fs::write(&pa, body.replace("claim/b", "claim/q")).unwrap();
        let (r3, built) = open_current_with(&index, claims, LONG, IN_PLACE).unwrap();
        assert_eq!(built.unwrap().claims_loaded, 4);
        assert_eq!(count(&r3), 4);
        assert_eq!(count(&r2), 4, "an open reader keeps its snapshot");
    }

    #[test]
    fn unusable_index_is_rebuilt() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path();
        let index = claims.join("_view2.gamma");
        LogWriter::new(claims)
            .unwrap()
            .append(A, &claim("a"))
            .unwrap();
        fs::write(&index, b"not a redb file").unwrap();
        let (db, built) = open_current_with(&index, claims, LONG, COPY).unwrap();
        assert!(built.is_some());
        assert_eq!(count(&db), 1);
    }
}
