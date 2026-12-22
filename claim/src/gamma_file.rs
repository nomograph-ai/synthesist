//! Publishing a gamma index file, and the mode it is shared in.
//!
//! A rebuild never rewrites the live index file in place. It builds a
//! complete index in a uniquely named temp file in the same directory
//! (`<index-name>.tmp-<pid>-<nanos>-<seq>`), commits it durably, and
//! atomically renames it over the index path. Consequences:
//!
//! - The index file holds only the pages of one build, so it does not
//!   grow across rebuilds.
//! - A process that opens the index path sees either the previous
//!   complete index or the new complete index, never a half-built one.
//! - Rebuilds are serialised by the rebuild lock (`gamma_shared`), but
//!   publication does not depend on it: if several processes did
//!   rebuild at once, each writes its own temp file and the last rename
//!   wins, with a complete index. A process that already has the old
//!   file open keeps reading the old inode.
//! - A builder that crashes leaves its temp file behind. Each rebuild
//!   first sweeps temp files older than [`STALE_TEMP_AGE`] that no live
//!   process holds open (probed through redb's own file lock), so a
//!   temp file another process is still building into is never removed.
//!
//! The builder closes its writable handle and opens the temp file
//! READ-ONLY before the rename: after the rename that handle IS the
//! published index (same inode), so the building process never has to
//! reopen the path, and the published file is never held for writing,
//! so other processes' shared read-only opens never wait on a builder.
//!
//! An update of a SMALL index ([`copy_and_publish`]) is published the
//! same way: the published file is copied (through the page cache, so
//! the copy's pages stay warm), the appended lines are indexed into the
//! copy, and the copy is renamed over the index. Larger indexes are
//! updated in place by `gamma_shared`, which is why every process opens
//! the published file in redb's `SingleWriter` mode
//! ([`shared_builder`], [`open_read_only_file`]).

use std::fs::{self, File};
use std::io::ErrorKind;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use redb::{
    BackendError, ConcurrencyMode, Database, DatabaseError, ReadOnlyDatabase, StorageBackend,
    StorageError,
};

/// Separator between the index file name and the unique temp suffix.
const TEMP_INFIX: &str = ".tmp-";

/// Temp files younger than this are never swept. It covers the moment
/// between reserving a temp name and redb taking its file lock, and a
/// clock that moved a little; a builder older than this holds the lock.
pub(crate) const STALE_TEMP_AGE: Duration = Duration::from_secs(60);

/// Per-process sequence number for unique temp names.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// File name prefix shared by every temp file of `index_path`.
fn temp_prefix(index_path: &Path) -> Result<String> {
    let name = index_path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("index path {} has no file name", index_path.display()))?;
    Ok(format!("{}{TEMP_INFIX}", name.to_string_lossy()))
}

/// Reserve a new, unique temp file next to `index_path` (created empty
/// with `create_new`, so two builders can never share one).
fn reserve_temp(index_path: &Path) -> Result<PathBuf> {
    let dir = index_path.parent().unwrap_or(Path::new("."));
    let prefix = temp_prefix(index_path)?;
    let pid = std::process::id();
    loop {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("{prefix}{pid}-{nanos}-{seq}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(e).with_context(|| format!("create temp index {}", path.display()));
            }
        }
    }
}

/// Removes the temp file on drop unless disarmed (failed or abandoned
/// builds leave nothing behind).
struct TempGuard(Option<PathBuf>);

impl TempGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(p);
        }
    }
}

/// A redb file backend that skips `sync_data`.
///
/// redb fsyncs on database creation, on every durable commit and on
/// close, which protects a file that is live while it is written. A temp
/// build file is not live: if the machine crashes mid-build the file is
/// garbage and is swept later. So the build skips those fsyncs and makes
/// the file durable with ONE `sync_data`, after the build's writable
/// handle is closed and before the rename. Nothing writes through this
/// backend after that.
#[derive(Debug)]
struct BuildBackend {
    inner: redb::backends::FileBackend,
}

impl StorageBackend for BuildBackend {
    fn len(&self) -> std::result::Result<u64, BackendError> {
        self.inner.len()
    }
    fn read(&self, offset: u64, out: &mut [u8]) -> std::result::Result<(), BackendError> {
        self.inner.read(offset, out)
    }
    fn set_len(&self, len: u64) -> std::result::Result<(), BackendError> {
        self.inner.set_len(len)
    }
    fn sync_data(&self) -> std::result::Result<(), BackendError> {
        Ok(())
    }
    fn write(&self, offset: u64, data: &[u8]) -> std::result::Result<(), BackendError> {
        self.inner.write(offset, data)
    }
    fn close(&self) -> std::result::Result<(), BackendError> {
        self.inner.close()
    }
    fn try_lock_range(
        &self,
        start: Bound<u64>,
        end: Bound<u64>,
    ) -> std::result::Result<bool, BackendError> {
        self.inner.try_lock_range(start, end)
    }
    fn try_lock_shared_range(
        &self,
        start: Bound<u64>,
        end: Bound<u64>,
    ) -> std::result::Result<bool, BackendError> {
        self.inner.try_lock_shared_range(start, end)
    }
    fn lock_range(
        &self,
        start: Bound<u64>,
        end: Bound<u64>,
    ) -> std::result::Result<(), BackendError> {
        self.inner.lock_range(start, end)
    }
    fn lock_shared_range(
        &self,
        start: Bound<u64>,
        end: Bound<u64>,
    ) -> std::result::Result<(), BackendError> {
        self.inner.lock_shared_range(start, end)
    }
    fn unlock_range(
        &self,
        start: Bound<u64>,
        end: Bound<u64>,
    ) -> std::result::Result<(), BackendError> {
        self.inner.unlock_range(start, end)
    }
    fn query_lock_range(
        &self,
        start: Bound<u64>,
        end: Bound<u64>,
    ) -> std::result::Result<bool, BackendError> {
        self.inner.query_lock_range(start, end)
    }
}

/// Build a fresh index with `fill` into a temp file next to
/// `index_path`, then atomically rename it over `index_path`.
///
/// Returns a READ-ONLY handle on the published file and `fill`'s
/// result. The writable build handle is closed before publication and
/// the read-only handle is opened on the temp file before the rename,
/// so the published file is never held for writing (other processes'
/// read-only opens never wait on it) and the handle returned is exactly
/// the index this call built. On any error before the rename the temp
/// file is removed and the existing index is untouched.
pub(crate) fn build_and_publish<T>(
    index_path: &Path,
    fill: impl FnOnce(&Database) -> Result<T>,
) -> Result<(ReadOnlyDatabase, T)> {
    sweep_stale_temps(index_path);
    let tmp = reserve_temp(index_path)?;
    let guard = TempGuard(Some(tmp.clone()));
    let (db, syncer) = open_temp(&tmp)?;
    let out = fill(&db)?;
    let ro = publish(index_path, guard, db, syncer)?;
    Ok((ro, out))
}

/// Copy the published index at `index_path` into a temp file, let
/// `update` modify the copy, then publish it like [`build_and_publish`]:
/// one `sync_data`, a read-only reopen, a rename. For small indexes
/// only (the whole file is read into memory); the caller holds the
/// rebuild lock, so the file does not change while it is copied.
///
/// The bytes go through user space on purpose: a kernel copy
/// (`copy_file_range`, a reflink) would leave the new file's pages out
/// of the page cache and make the next reads cold. When `update`
/// returns `None` nothing is published and the temp file is removed.
pub(crate) fn copy_and_publish<T>(
    index_path: &Path,
    update: impl FnOnce(&Database) -> Result<Option<T>>,
) -> Result<Option<(ReadOnlyDatabase, T)>> {
    use std::io::Write;
    sweep_stale_temps(index_path);
    let bytes = fs::read(index_path).with_context(|| format!("read {}", index_path.display()))?;
    let tmp = reserve_temp(index_path)?;
    let guard = TempGuard(Some(tmp.clone()));
    fs::OpenOptions::new()
        .write(true)
        .open(&tmp)
        .and_then(|mut f| f.write_all(&bytes))
        .with_context(|| format!("copy gamma index to {}", tmp.display()))?;
    drop(bytes);
    let (mut db, syncer) = open_temp(&tmp)?;
    let Some(out) = update(&db)? else {
        // `guard` removes the temp file.
        return Ok(None);
    };
    // A small redb file doubles when a commit outgrows it; compact so
    // the published copy (and the next update's copy) stays the size of
    // its data. Cheap here: the temp file is written without fsyncs.
    db.compact(redb::CompactionMode::Balanced)
        .context("compact updated gamma index")?;
    let ro = publish(index_path, guard, db, syncer)?;
    Ok(Some((ro, out)))
}

/// A builder for the SHARED mode every process opens the published
/// index in: redb's `SingleWriter` concurrency mode. Read-only handles
/// take a shared lock on redb's "shared reader byte" and re-read the
/// header at every read transaction, so they follow the commits of the
/// one writer that `gamma_shared` lets update the file in place (see
/// there), while each read transaction keeps its snapshot.
pub(crate) fn shared_builder() -> redb::Builder {
    let mut b = redb::Builder::new();
    b.set_concurrency_mode(ConcurrencyMode::SingleWriter);
    b
}

/// Open the index held by `file` read-only, in the shared mode; where
/// the filesystem has no byte-range locks (redb reports `Unsupported`),
/// in redb's default exclusive mode instead. Returns the handle and
/// whether it is in the shared mode: only then may the index be updated
/// in place.
pub(crate) fn open_read_only_file(
    file: File,
) -> std::result::Result<(ReadOnlyDatabase, bool), DatabaseError> {
    let spare = file
        .try_clone()
        .map_err(|e| DatabaseError::Storage(StorageError::Io(e)))?;
    match shared_builder().open_read_only_with_backend(redb::backends::FileBackend::new(file)) {
        Ok(db) => Ok((db, true)),
        Err(DatabaseError::Storage(StorageError::Unsupported)) => redb::Builder::new()
            .open_read_only_with_backend(redb::backends::FileBackend::new(spare))
            .map(|db| (db, false)),
        Err(e) => Err(e),
    }
}

/// Open the temp file `tmp` for building through [`BuildBackend`].
/// Returns the database and a second handle for the final `sync_data`.
fn open_temp(tmp: &Path) -> Result<(Database, File)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(tmp)
        .with_context(|| format!("open temp gamma index {}", tmp.display()))?;
    let syncer = file
        .try_clone()
        .with_context(|| format!("clone handle of {}", tmp.display()))?;
    let backend = BuildBackend {
        inner: redb::backends::FileBackend::new(file),
    };
    let db = Database::builder()
        .create_with_backend(backend)
        .with_context(|| format!("open temp gamma index {}", tmp.display()))?;
    Ok((db, syncer))
}

/// Close `db` (built in the temp file `guard` holds), make the file
/// durable, reopen it read-only and rename it over `index_path`.
fn publish(
    index_path: &Path,
    mut guard: TempGuard,
    db: Database,
    syncer: File,
) -> Result<ReadOnlyDatabase> {
    let tmp = guard
        .0
        .clone()
        .ok_or_else(|| anyhow::anyhow!("temp gamma index already released"))?;
    // Close the writable handle: redb records a clean shutdown (a
    // read-only open refuses a file that was not closed cleanly) and
    // releases its exclusive lock.
    drop(db);
    // One fsync for the whole build, before the file becomes visible.
    syncer
        .sync_data()
        .with_context(|| format!("sync temp gamma index {}", tmp.display()))?;
    drop(syncer);
    let file =
        File::open(&tmp).with_context(|| format!("reopen temp gamma index {}", tmp.display()))?;
    let (ro, _) = open_read_only_file(file)
        .with_context(|| format!("reopen temp gamma index {} read-only", tmp.display()))?;
    match fs::rename(&tmp, index_path) {
        Ok(()) => {}
        // Our temp file was removed under us. The open database is still
        // complete and correct for this process; it just is not
        // published, so the next process rebuilds.
        Err(e) if e.kind() == ErrorKind::NotFound => {
            guard.disarm();
            return Ok(ro);
        }
        Err(e) => {
            return Err(e).with_context(|| {
                format!(
                    "publish gamma index {} -> {}",
                    tmp.display(),
                    index_path.display()
                )
            });
        }
    }
    guard.disarm();
    // The directory is deliberately not fsynced: the index is a cache,
    // and a rename lost in a crash leaves the previous complete index,
    // which the next open finds stale and rebuilds.
    Ok(ro)
}

/// Remove temp files of `index_path` left behind by crashed builds.
///
/// Best effort and conservative: a temp file is removed only when it is
/// older than [`STALE_TEMP_AGE`] AND redb reports that no process has it
/// open for writing. Returns the number of files removed.
pub(crate) fn sweep_stale_temps(index_path: &Path) -> usize {
    let Ok(prefix) = temp_prefix(index_path) else {
        return 0;
    };
    let dir = index_path.parent().unwrap_or(Path::new("."));
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        let old_enough = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age >= STALE_TEMP_AGE);
        if !old_enough {
            continue;
        }
        // A builder holds redb's exclusive lock on its temp file for the
        // whole build: a read-only open is then refused. Any other
        // outcome (opens, needs repair, empty, unreadable) means no live
        // builder.
        match redb::Builder::new().open_read_only(&path) {
            Err(DatabaseError::DatabaseAlreadyOpen | DatabaseError::LockProtocolMismatch) => {
                continue;
            }
            Ok(db) => drop(db),
            Err(_) => {}
        }
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use redb::{ReadableDatabase, ReadableTableMetadata, TableDefinition};
    use tempfile::TempDir;

    const T: TableDefinition<u64, u64> = TableDefinition::new("t");

    fn fill_n(db: &Database, n: u64) -> Result<u64> {
        let w = db.begin_write()?;
        {
            let mut t = w.open_table(T)?;
            for i in 0..n {
                t.insert(i, i)?;
            }
        }
        w.commit()?;
        Ok(n)
    }

    fn temps(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(TEMP_INFIX))
            .collect()
    }

    fn set_old(path: &Path) {
        let old = SystemTime::now() - 2 * STALE_TEMP_AGE;
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(old)
            .unwrap();
    }

    #[test]
    fn publish_replaces_index_and_leaves_no_temp() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_view.gamma");
        let (db, n) = build_and_publish(&index, |db| fill_n(db, 10)).unwrap();
        assert_eq!(n, 10);
        // The returned handle is the published file.
        let r = db.begin_read().unwrap();
        assert_eq!(r.open_table(T).unwrap().len().unwrap(), 10);
        drop(r);
        drop(db);
        assert!(index.exists());
        assert!(temps(tmp.path()).is_empty());
    }

    #[test]
    fn failed_build_leaves_old_index_and_no_temp() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_view.gamma");
        drop(build_and_publish(&index, |db| fill_n(db, 3)).unwrap());
        let before = fs::read(&index).unwrap();
        let err = build_and_publish(&index, |_| -> Result<()> { anyhow::bail!("boom") });
        assert!(err.is_err());
        assert_eq!(fs::read(&index).unwrap(), before);
        assert!(temps(tmp.path()).is_empty());
    }

    #[test]
    fn concurrent_builders_each_publish_a_complete_index() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_view.gamma");
        let handles: Vec<_> = (0..6u64)
            .map(|k| {
                let index = index.clone();
                std::thread::spawn(move || {
                    let (db, n) = build_and_publish(&index, |db| fill_n(db, 500 + k)).unwrap();
                    drop(db);
                    n
                })
            })
            .collect();
        let sizes: Vec<u64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let db = Database::open(&index).unwrap();
        let r = db.begin_read().unwrap();
        let got = r.open_table(T).unwrap().len().unwrap();
        assert!(
            sizes.contains(&got),
            "published index is one complete build"
        );
        assert!(temps(tmp.path()).is_empty());
    }

    #[test]
    fn sweep_removes_old_abandoned_temps_only() {
        let tmp = TempDir::new().unwrap();
        let index = tmp.path().join("_view.gamma");
        let prefix = temp_prefix(&index).unwrap();

        // Abandoned empty reservation and an abandoned complete build.
        let empty = tmp.path().join(format!("{prefix}1-1-0"));
        fs::write(&empty, b"").unwrap();
        let built = tmp.path().join(format!("{prefix}1-1-1"));
        fill_n(&Database::create(&built).unwrap(), 5).unwrap();
        // A young temp file: possibly a builder that has not locked yet.
        let young = tmp.path().join(format!("{prefix}1-1-2"));
        fs::write(&young, b"").unwrap();
        // An old temp file a live builder holds open.
        let live = tmp.path().join(format!("{prefix}1-1-3"));
        let live_db = Database::create(&live).unwrap();
        // Unrelated files are never touched.
        let other = tmp.path().join("_view.gamma.keep");
        fs::write(&other, b"x").unwrap();

        for p in [&empty, &built, &live, &other] {
            set_old(p);
        }
        assert_eq!(sweep_stale_temps(&index), 2);
        assert!(!empty.exists() && !built.exists());
        assert!(young.exists(), "young temp must survive");
        assert!(live.exists(), "temp held by a live builder must survive");
        assert!(other.exists());
        drop(live_db);
    }
}
