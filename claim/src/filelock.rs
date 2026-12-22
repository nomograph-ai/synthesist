//! Advisory whole-file locks for the per-asserter claim logs, and for
//! the gamma index's rebuild lock file (`gamma_shared`).
//!
//! The lock is BSD `flock(2)` on the log file itself, not `fcntl` record
//! locks and not a separate lock file:
//!
//! - `flock` locks belong to the open file description, so two handles
//!   opened in the same process (two threads, two `LogWriter`s) exclude
//!   each other exactly like two processes do. `fcntl` locks are
//!   per-process and would let same-process writers through, and they
//!   are dropped when *any* handle on the file is closed.
//! - Locking the log itself adds no file to the git-tracked asserter
//!   directory. The writer re-checks after locking that the path still
//!   names the locked inode (see `log::open_locked`), which covers the
//!   file being replaced by a rename.
//! - The kernel releases the lock when the handle is closed or the
//!   process dies, so a crashed writer never leaves a stale lock.
//!
//! The crate's MSRV (1.88) predates `std::fs::File::lock` (stable in
//! 1.89), so the call goes through `libc`, which was already in the
//! dependency graph. Linux and macOS both provide `flock`. On non-Unix
//! targets the functions are no-ops: appends there keep single-writer
//! semantics only.

use std::fs::File;
use std::io;

/// Block until an exclusive lock on `file` is held.
pub(crate) fn lock_exclusive(file: &File) -> io::Result<()> {
    imp::flock(file, imp::LOCK_EX)
}

/// Take an exclusive lock on `file` if no other handle holds one.
/// Returns `Ok(false)` instead of blocking when it is held elsewhere.
pub(crate) fn try_lock_exclusive(file: &File) -> io::Result<bool> {
    imp::try_flock(file, imp::LOCK_EX)
}

/// Block until a shared lock on `file` is held.
pub(crate) fn lock_shared(file: &File) -> io::Result<()> {
    imp::flock(file, imp::LOCK_SH)
}

/// Release whatever lock this handle holds. Closing the handle also
/// releases it; this exists for readers that keep the handle open.
pub(crate) fn unlock(file: &File) -> io::Result<()> {
    imp::flock(file, imp::LOCK_UN)
}

/// True when `err` means the filesystem does not support `flock` at
/// all (some network or FUSE mounts), as opposed to a real failure.
pub(crate) fn is_unsupported(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ENOLCK) {
        return true;
    }
    false
}

#[cfg(unix)]
mod imp {
    use std::fs::File;
    use std::io;
    use std::os::unix::io::AsRawFd;

    pub(super) const LOCK_EX: i32 = libc::LOCK_EX;
    pub(super) const LOCK_SH: i32 = libc::LOCK_SH;
    pub(super) const LOCK_UN: i32 = libc::LOCK_UN;

    pub(super) fn flock(file: &File, op: i32) -> io::Result<()> {
        loop {
            // SAFETY: `flock` only reads its two integer arguments; the
            // descriptor is valid for the lifetime of the borrowed `File`.
            let rc = unsafe { libc::flock(file.as_raw_fd(), op) };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    pub(super) fn try_flock(file: &File, op: i32) -> io::Result<bool> {
        match flock(file, op | libc::LOCK_NB) {
            Ok(()) => Ok(true),
            Err(e) if e.raw_os_error() == Some(libc::EWOULDBLOCK) => Ok(false),
            Err(e) => Err(e),
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use std::fs::File;
    use std::io;

    pub(super) const LOCK_EX: i32 = 0;
    pub(super) const LOCK_SH: i32 = 0;
    pub(super) const LOCK_UN: i32 = 0;

    pub(super) fn flock(_file: &File, _op: i32) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn try_flock(_file: &File, _op: i32) -> io::Result<bool> {
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn exclusive_lock_excludes_a_second_handle_in_the_same_process() {
        use std::os::unix::io::AsRawFd;
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("f");
        std::fs::write(&p, b"").unwrap();
        let a = File::open(&p).unwrap();
        let b = File::open(&p).unwrap();
        lock_exclusive(&a).unwrap();
        // SAFETY: valid descriptor, integer flags only.
        let rc = unsafe { libc::flock(b.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        assert_eq!(rc, -1, "second handle must not get the lock");
        unlock(&a).unwrap();
        lock_shared(&b).unwrap();
        unlock(&b).unwrap();
    }
}
