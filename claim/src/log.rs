//! Per-asserter append-only claim log writer.
//!
//! [`LogWriter`] writes one JSON-LD document per call to the file
//! `claims/<asserter-dir>/log.jsonl`. Each line is a compact JSON-LD
//! claim terminated by a newline.
//!
//! ## Write strategy: locked append
//!
//! Several processes may append to one log at once (an agent and its
//! sub-agent sharing a session, a retried command). Each append:
//!
//! 1. Opens `log.jsonl` with `O_APPEND` (creating it if absent).
//! 2. Takes an exclusive advisory `flock` on it (see `filelock`),
//!    waiting for any other writer, then re-checks that the path still
//!    names the locked file (it may have been replaced by a rename; if
//!    so, reopen and retry).
//! 3. Reads the last byte of the file. If the file is non-empty and
//!    does not end in `\n`, the tail is a torn line (see below) and a
//!    `\n` is prepended to the new line.
//! 4. Writes the whole line (`[\n]<json>\n`) in one `write_all` and
//!    `fsync`s the file; if the file was empty it also `fsync`s the
//!    asserter directory so a newly created file's entry is durable.
//! 5. Closes the file, which releases the lock.
//!
//! The cost of an append is independent of log size: nothing is read
//! except the last byte.
//!
//! ### Torn tails (crash recovery)
//!
//! A writer killed mid-write, or a full disk, can leave a final line
//! with no `\n`. That line was never acknowledged (its `append` did not
//! return `Ok`). The recovery rule is append-only:
//!
//! - The next append terminates the fragment with `\n` before writing
//!   its own line, so it never glues onto the fragment. The fragment
//!   stays in the file as its own line; no byte is ever removed.
//! - Readers treat the fragment exactly as any other unparseable line:
//!   [`ClaimIter`] yields an `Err` for it and continues. If the
//!   unterminated tail happens to be a complete JSON object (a hand
//!   edit that dropped the final newline), it parses and is kept.
//!
//! Removing the fragment instead (truncating to the last `\n`) was
//! rejected: the `heads` staleness signal is a per-file line count, and
//! truncate-then-append would leave the count unchanged while the
//! content changed, so a cached index could miss the new claim.
//!
//! ### Readers see whole appends only
//!
//! Readers do not hold the lock while reading. When [`ClaimIter`] opens
//! a log it takes a shared lock just long enough to read the file
//! length, then reads only up to that length. A writer holds the
//! exclusive lock for its whole write, so that length always falls on
//! a line boundary: a reader never sees a half-written line from a
//! live writer.
//!
//! ### Older binaries
//!
//! Binaries before this change appended by rewriting the whole log to a
//! fixed `log.jsonl.tmp` and renaming it over `log.jsonl`, without a
//! lock. This writer never reads, writes or deletes `log.jsonl.tmp`, so
//! a leftover one is harmless (readers only open `log.jsonl`); it is not
//! deleted because an old binary may be using it at that moment. An old
//! binary running beside a new one ignores the lock: its rename can
//! still drop a line a new writer appended between the old binary's read
//! and its rename, the same loss two old binaries already suffer with
//! each other. New writers never touch the temp file, so they cause no
//! new failures in old ones.
//!
//! ## Asserter directory naming
//!
//! Asserter strings follow the convention `<class>:<scope>:<id>[:<session>]`
//! (e.g., `user:local:agd:edc-bootstrap`). Colons are legal in macOS
//! and Linux directory names but can cause confusion in shell contexts
//! and some tooling.
//!
//! This module maps colons to hyphens for directory names:
//!
//! ```text
//! user:local:agd:edc-bootstrap  -->  user-local-agd-edc-bootstrap
//! ```
//!
//! The mapping is one-to-one. The v2.5 asserter convention does not
//! permit hyphens in the `<class>` or `<scope>` segments, so
//! collisions are not expected in practice. macOS and Linux both permit
//! hyphens in directory names; the resulting paths are identical on
//! both platforms.
//!
//! `dir_name_for_asserter` lives here as a private helper with a public
//! wrapper, kept next to its sole `LogWriter` call site.

use anyhow::{Context, Result, bail};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::filelock;

use serde_json::Value;

/// A newtype wrapping the `@id` string of a written claim.
///
/// The value is the raw JSON-LD `@id` field, e.g. `"synthesist:claim/abc123"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimId(pub String);

impl ClaimId {
    /// Borrow the underlying `@id` string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ClaimId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Writer that appends one JSON-LD claim per call to the appropriate
/// per-asserter log file inside a claims directory.
///
/// The writer does not hold any open file handle; each [`Self::append`]
/// call opens the log, appends one whole line under an exclusive lock,
/// `fsync`s, and closes it. Safe for concurrent writers to one log, in
/// one process or many (see the module docs).
pub struct LogWriter {
    claims_dir: PathBuf,
}

impl LogWriter {
    /// Create a new `LogWriter` rooted at `claims_dir`.
    ///
    /// The directory must exist; this function does not create it.
    pub fn new(claims_dir: &Path) -> Result<Self> {
        if !claims_dir.exists() {
            bail!("claims directory does not exist: {}", claims_dir.display());
        }
        if !claims_dir.is_dir() {
            bail!("claims path is not a directory: {}", claims_dir.display());
        }
        Ok(Self {
            claims_dir: claims_dir.to_owned(),
        })
    }

    /// Append one JSON-LD claim document to the per-asserter log.
    ///
    /// # Validation
    ///
    /// The document must be a JSON object with all four required
    /// envelope predicates:
    /// - `@id`
    /// - `@type`
    /// - `prov:generatedAtTime`
    /// - `prov:wasAttributedTo`
    ///
    /// Any missing field produces a structured error naming the field.
    ///
    /// # Routing
    ///
    /// Writes to `claims/<dir_name>/log.jsonl` where `<dir_name>` is
    /// derived from `asserter` via [`dir_name_for_asserter`]. The
    /// asserter subdirectory is created if it does not already exist.
    ///
    /// # Returns
    ///
    /// The `@id` value of the claim, wrapped as [`ClaimId`].
    pub fn append(&self, asserter: &str, doc: &Value) -> Result<ClaimId> {
        // -- Validate envelope --
        let obj = doc
            .as_object()
            .context("claim document must be a JSON object")?;

        let required = [
            "@id",
            "@type",
            "prov:generatedAtTime",
            "prov:wasAttributedTo",
        ];
        for field in &required {
            if !obj.contains_key(*field) {
                bail!(
                    "claim document is missing required envelope field: {}",
                    field
                );
            }
        }

        let claim_id = obj["@id"]
            .as_str()
            .context("@id must be a string")?
            .to_owned();

        // -- Resolve the asserter directory --
        //
        // `dir_name_for_asserter` rejects path-unsafe segments (`/`,
        // `\`, `..`, NUL, control chars) before we ever build a path, so
        // the join below cannot escape `claims_dir`. We additionally
        // assert containment of the joined path as defense in depth.
        let dir_name = dir_name_for_asserter(asserter)
            .with_context(|| format!("refusing to write claim for asserter {asserter:?}"))?;
        let asserter_dir = self.claims_dir.join(&dir_name);
        if asserter_dir.parent() != Some(self.claims_dir.as_path()) {
            bail!(
                "asserter directory {} escapes claims root {}",
                asserter_dir.display(),
                self.claims_dir.display()
            );
        }
        if !asserter_dir.exists() {
            fs::create_dir_all(&asserter_dir).with_context(|| {
                format!(
                    "failed to create asserter directory: {}",
                    asserter_dir.display()
                )
            })?;
        }

        let log_path = asserter_dir.join("log.jsonl");

        // -- Serialize the new claim line --
        //
        // Compact serde_json output never contains a raw newline (string
        // newlines are escaped), so this is exactly one line.
        let json = serde_json::to_vec(doc).context("failed to serialize claim document to JSON")?;

        // -- Locked O_APPEND write (see module docs) --
        let mut file = open_locked(&log_path)?;
        let len = file
            .metadata()
            .with_context(|| format!("failed to stat log: {}", log_path.display()))?
            .len();
        let torn_tail = len > 0
            && last_byte(&mut file, len)
                .with_context(|| format!("failed to read log tail: {}", log_path.display()))?
                != b'\n';

        let mut buf = Vec::with_capacity(json.len() + 2);
        if torn_tail {
            // Terminate the unacknowledged fragment so it stays its own
            // (unparseable) line instead of absorbing ours.
            buf.push(b'\n');
        }
        buf.extend_from_slice(&json);
        buf.push(b'\n');

        file.write_all(&buf)
            .with_context(|| format!("failed to append to log: {}", log_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to fsync log: {}", log_path.display()))?;

        // A file that was empty may have just been created: make its
        // directory entry durable too. Done under the lock, so whichever
        // writer appends first to a new file covers every later one.
        if len == 0 {
            File::open(&asserter_dir)
                .and_then(|d| d.sync_all())
                .with_context(|| {
                    format!(
                        "failed to fsync asserter directory: {}",
                        asserter_dir.display()
                    )
                })?;
        }

        // Dropping `file` closes it and releases the lock.
        Ok(ClaimId(claim_id))
    }
}

/// How many times [`open_locked`] reopens a log that was replaced under
/// it before giving up. Each retry means another process renamed or
/// recreated the file between our open and our lock; a handful is
/// plenty unless something is rewriting it in a tight loop.
const REOPEN_ATTEMPTS: usize = 64;

/// Open `log_path` for append (creating it if absent) and hold an
/// exclusive lock on it.
///
/// After the lock is held, checks that `log_path` still names the
/// locked file. An older binary's temp+rename, a `git checkout`, or a
/// delete can replace the file between open and lock; appending to the
/// orphaned inode would lose the line, so reopen and retry instead.
fn open_locked(log_path: &Path) -> Result<File> {
    for _ in 0..REOPEN_ATTEMPTS {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(log_path)
            .with_context(|| format!("failed to open log for append: {}", log_path.display()))?;
        if let Err(e) = filelock::lock_exclusive(&file) {
            if filelock::is_unsupported(&e) {
                // The filesystem has no flock: keep the pre-lock
                // single-writer behaviour rather than refusing to write.
                return Ok(file);
            }
            return Err(e).with_context(|| format!("failed to lock log: {}", log_path.display()));
        }
        if still_names(&file, log_path)
            .with_context(|| format!("failed to stat log: {}", log_path.display()))?
        {
            return Ok(file);
        }
    }
    bail!(
        "log {} kept being replaced while waiting for its lock; retry the append",
        log_path.display()
    )
}

/// True when `path` currently refers to the same file as `file`.
#[cfg(unix)]
fn still_names(file: &File, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let held = file.metadata()?;
    match fs::metadata(path) {
        Ok(now) => Ok(now.dev() == held.dev() && now.ino() == held.ino()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Non-Unix targets have no lock (see `filelock`); assume unchanged.
#[cfg(not(unix))]
fn still_names(_file: &File, _path: &Path) -> std::io::Result<bool> {
    Ok(true)
}

/// Read the byte at offset `len - 1`. `len` must be non-zero.
///
/// The handle is in append mode, so moving the read position here does
/// not affect where the next write lands.
fn last_byte(file: &mut File, len: u64) -> std::io::Result<u8> {
    let mut b = [0u8; 1];
    file.seek(SeekFrom::Start(len - 1))?;
    file.read_exact(&mut b)?;
    Ok(b[0])
}

/// Length of `file` as seen with no append in progress.
///
/// Takes a shared lock for just the `stat`, so a concurrent writer's
/// line is either entirely inside the returned length or entirely
/// outside it. If locking fails, falls back to the unlocked length:
/// that can include a partial line, which then reads as one malformed
/// line, the pre-lock behaviour.
fn settled_len(file: &File) -> std::io::Result<u64> {
    let locked = filelock::lock_shared(file).is_ok();
    let len = file.metadata().map(|m| m.len());
    if locked {
        // Closing the handle would also release it; readers keep the
        // handle open while iterating, so release now.
        let _ = filelock::unlock(file);
    }
    len
}

/// Reject any asserter string that would escape the per-asserter claims
/// directory once mapped to a directory name.
///
/// This is the central choke point for the path-traversal class of bugs.
/// The asserter value can arrive from untrusted sources (a raw
/// `--session` / `SYNTHESIST_SESSION` value, `$USER`, or a
/// `prov:wasAttributedTo` IRI pulled from an import file), and the
/// directory name is joined onto `claims/` before a write. A value
/// containing `/`, `\`, `..`, a NUL, or any other path-separator or
/// control character could redirect that write outside the claims tree.
///
/// Colons are the one expected separator (mapped to hyphens by
/// [`dir_name_for_asserter`]); everything else that could change the
/// joined path's meaning is rejected here with a clean error rather than
/// a panic.
fn reject_unsafe_asserter(asserter: &str) -> Result<()> {
    if asserter.is_empty() {
        bail!("asserter is empty; refusing to derive a claims directory name");
    }
    // Whole-string traversal token.
    if asserter == ".." || asserter == "." {
        bail!("path-unsafe asserter segment: {asserter:?}");
    }
    for ch in asserter.chars() {
        match ch {
            '/' | '\\' => bail!("path-unsafe asserter contains a path separator: {asserter:?}"),
            '\0' => bail!("path-unsafe asserter contains a NUL byte: {asserter:?}"),
            c if c.is_control() => {
                bail!("path-unsafe asserter contains a control character: {asserter:?}")
            }
            _ => {}
        }
    }
    // A `..` token can hide between colons (e.g. `user:..:agd`) or be the
    // raw value. Colons become hyphens in the dir name, so a literal `..`
    // segment survives only if it appears un-split; guard the colon-split
    // segments too for defense in depth.
    for seg in asserter.split(':') {
        if seg == ".." || seg == "." {
            bail!("path-unsafe asserter segment: {asserter:?}");
        }
    }
    Ok(())
}

/// Convert an asserter string to a filesystem-safe directory name.
///
/// Colons (`:`) are replaced with hyphens (`-`). The mapping is
/// deterministic and identical on macOS and Linux.
///
/// Path-unsafe asserters (containing `/`, `\`, `..`, a NUL, or other
/// path-separator / control characters) are **rejected** with a clean
/// error rather than silently producing a name that could escape the
/// claims directory. This is the single choke point that closes the
/// path-traversal vectors for every write path that routes through
/// [`LogWriter::append`].
///
/// Examples:
/// - `user:local:agd` -> `user-local-agd`
/// - `user:local:agd:edc-bootstrap` -> `user-local-agd-edc-bootstrap`
/// - `agent:claude-opus-4-7:sess-abc` -> `agent-claude-opus-4-7-sess-abc`
///
/// Kept as a free function for ergonomic call sites that have only the
/// raw asserter string. Parsed asserters should prefer
/// [`crate::asserter::Asserter::dir_name`] which validates the format
/// before returning the directory name.
pub fn dir_name_for_asserter(asserter: &str) -> Result<String> {
    reject_unsafe_asserter(asserter)?;
    Ok(asserter.replace(':', "-"))
}

//
// LogReader: walk the union of per-asserter log files.
//

/// One claim materialized from a log line.
///
/// `id` is the claim's `@id` value pulled from the parsed document.
/// `raw` is the full JSON-LD doc as a `serde_json::Value`. Callers that
/// want typed access against a module schema (e.g., synthesist:Task) walk
/// the raw value themselves.
#[derive(Debug, Clone)]
pub struct Claim {
    pub id: ClaimId,
    pub raw: Value,
}

/// Iterates the union of all asserter logs under a claims directory.
///
/// Order is deterministic: asserter directories are sorted
/// lexicographically by name; within each, lines are yielded in file
/// order. The pseudo-asserter `bootstrap` (for `genesis.jsonld` at the
/// top level of `claims/`) is yielded first if the file exists.
///
/// Order across asserters is NOT time-sorted; callers that need
/// `prov:generatedAtTime` ordering must sort the yielded claims after
/// the fact.
pub struct LogReader {
    claims_dir: PathBuf,
}

impl LogReader {
    /// Open the claims directory for reading.
    ///
    /// The directory does not have to exist; an empty or missing
    /// directory yields zero claims with no error.
    pub fn new(claims_dir: &Path) -> Result<Self> {
        Ok(Self {
            claims_dir: claims_dir.to_path_buf(),
        })
    }

    /// Return the root claims directory this reader iterates.
    pub fn claims_dir(&self) -> &Path {
        &self.claims_dir
    }

    /// Yield claims one at a time, in the order described above.
    ///
    /// Each item is a `Result` so the iteration can continue past a
    /// malformed line. The caller can `filter_map(Result::ok)` to skip
    /// errors, or collect and inspect them.
    pub fn iter_claims(&self) -> ClaimIter {
        ClaimIter::new(&self.claims_dir)
    }
}

/// Iterator over claims in a [`LogReader`].
///
/// Implements two-tier iteration: outer over (genesis + asserter
/// directories), inner over lines within each log file.
pub struct ClaimIter {
    sources: std::vec::IntoIter<PathBuf>,
    current_lines: Option<std::io::Lines<std::io::BufReader<std::io::Take<fs::File>>>>,
}

impl ClaimIter {
    fn new(claims_dir: &Path) -> Self {
        let sources = enumerate_log_sources(claims_dir);
        Self {
            sources: sources.into_iter(),
            current_lines: None,
        }
    }

    fn open_next(&mut self) -> Option<()> {
        let path = self.sources.next()?;
        match fs::File::open(&path) {
            Ok(f) => {
                use std::io::BufRead;
                // Read only up to a length taken while no append was in
                // progress, so a live writer's line is seen whole or not
                // at all (see module docs). Lines appended after this
                // point are left for the next read.
                // If even `stat` fails, read to EOF as before rather than
                // dropping the file.
                let len = settled_len(&f).unwrap_or(u64::MAX);
                let reader = std::io::BufReader::new(f.take(len));
                self.current_lines = Some(reader.lines());
                Some(())
            }
            Err(_) => {
                // File disappeared between enumeration and open. Skip
                // it and try the next source.
                self.open_next()
            }
        }
    }
}

impl Iterator for ClaimIter {
    type Item = Result<Claim>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(ref mut lines) = self.current_lines {
                match lines.next() {
                    Some(Ok(line)) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        return Some(parse_line(&line));
                    }
                    Some(Err(e)) => {
                        return Some(Err(anyhow::anyhow!("read line: {}", e)));
                    }
                    None => {
                        self.current_lines = None;
                    }
                }
            } else if self.open_next().is_none() {
                return None;
            }
        }
    }
}

/// Enumerate the log files to read, in canonical order.
///
/// The genesis file `claims/genesis.jsonld` is first if it exists, then
/// the per-asserter `claims/<asserter-dir>/log.jsonl` files in
/// lexicographic order of asserter directory name.
fn enumerate_log_sources(claims_dir: &Path) -> Vec<PathBuf> {
    let mut sources = Vec::new();

    let genesis = claims_dir.join("genesis.jsonld");
    if genesis.exists() {
        sources.push(genesis);
    }

    let entries = match fs::read_dir(claims_dir) {
        Ok(e) => e,
        Err(_) => return sources,
    };

    let mut asserter_dirs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            // Skip the gitignored view and telemetry directories.
            !p.file_name()
                .map(|n| {
                    let s = n.to_string_lossy();
                    s.starts_with('_') || s.starts_with('.')
                })
                .unwrap_or(false)
        })
        .collect();
    asserter_dirs.sort();

    for dir in asserter_dirs {
        let log = dir.join("log.jsonl");
        if log.exists() {
            sources.push(log);
        }
    }

    sources
}

fn parse_line(line: &str) -> Result<Claim> {
    let raw: Value = serde_json::from_str(line).with_context(|| "parse JSON-LD line")?;
    let id = raw
        .get("@id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("line missing @id"))?
        .to_string();
    Ok(Claim {
        id: ClaimId(id),
        raw,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    /// Build a minimal valid claim document for testing.
    fn make_claim(id: &str, asserter_iri: &str) -> Value {
        json!({
            "@context": "https://nomograph.org/v3/context.jsonld",
            "@id": id,
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-29T00:00:00.000Z",
            "prov:wasAttributedTo": asserter_iri,
            "synthesist:summary": "test claim"
        })
    }

    // -- Acceptance criterion 1 --
    //
    // Append 100 claims with the same asserter, read the file back,
    // count 100 lines, verify each parses as JSON-LD (i.e. as a JSON
    // object with @id).
    #[test]
    fn append_100_claims_same_asserter() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        let asserter = "user:local:agd";
        for i in 0..100 {
            let id = format!("synthesist:claim/{:016x}", i);
            let doc = make_claim(&id, "asserter:user:local:agd");
            let claim_id = writer.append(asserter, &doc).unwrap();
            assert_eq!(claim_id.as_str(), id);
        }

        let log_path = tmp.path().join("user-local-agd").join("log.jsonl");
        assert!(log_path.exists(), "log file must exist");

        let content = fs::read_to_string(&log_path).unwrap();
        let lines: Vec<&str> = content.lines().collect();

        assert_eq!(lines.len(), 100, "expected 100 lines, got {}", lines.len());

        for (i, line) in lines.iter().enumerate() {
            let parsed: Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("line {} failed to parse as JSON: {}", i, e));
            assert!(parsed.get("@id").is_some(), "line {} missing @id", i);
            assert!(parsed.get("@type").is_some(), "line {} missing @type", i);
            assert!(
                parsed.get("prov:generatedAtTime").is_some(),
                "line {} missing prov:generatedAtTime",
                i
            );
            assert!(
                parsed.get("prov:wasAttributedTo").is_some(),
                "line {} missing prov:wasAttributedTo",
                i
            );
        }
    }

    // -- Acceptance criterion 2 --
    //
    // Append claims for two different asserters in interleaved order,
    // verify two log files exist with correct line counts each.
    #[test]
    fn append_interleaved_two_asserters() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        let asserter_a = "user:local:alice";
        let asserter_b = "agent:claude-opus-4-7:sess-xyz";

        let mut count_a = 0usize;
        let mut count_b = 0usize;

        for i in 0..60 {
            if i % 3 == 0 {
                // Every third write goes to B; others go to A.
                let id = format!("synthesist:claim/b{:015x}", i);
                let doc = make_claim(&id, "asserter:agent:claude-opus-4-7:sess-xyz");
                writer.append(asserter_b, &doc).unwrap();
                count_b += 1;
            } else {
                let id = format!("synthesist:claim/a{:015x}", i);
                let doc = make_claim(&id, "asserter:user:local:alice");
                writer.append(asserter_a, &doc).unwrap();
                count_a += 1;
            }
        }

        // Verify directory names.
        let dir_a = tmp.path().join("user-local-alice");
        let dir_b = tmp.path().join("agent-claude-opus-4-7-sess-xyz");
        assert!(dir_a.is_dir(), "asserter-a directory must exist");
        assert!(dir_b.is_dir(), "asserter-b directory must exist");

        let content_a = fs::read_to_string(dir_a.join("log.jsonl")).unwrap();
        let content_b = fs::read_to_string(dir_b.join("log.jsonl")).unwrap();

        let lines_a: Vec<&str> = content_a.lines().collect();
        let lines_b: Vec<&str> = content_b.lines().collect();

        assert_eq!(
            lines_a.len(),
            count_a,
            "asserter-a: expected {} lines, got {}",
            count_a,
            lines_a.len()
        );
        assert_eq!(
            lines_b.len(),
            count_b,
            "asserter-b: expected {} lines, got {}",
            count_b,
            lines_b.len()
        );

        // Each line in both files must parse as a JSON object with @id.
        for line in lines_a.iter().chain(lines_b.iter()) {
            let parsed: Value = serde_json::from_str(line).unwrap();
            assert!(parsed.get("@id").is_some());
        }
    }

    // -- Acceptance criterion 3 --
    //
    // Append rejects a document missing any of the four required
    // envelope predicates with a structured error.
    #[test]
    fn append_rejects_missing_envelope_fields() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        let asserter = "user:local:agd";

        // Missing @id.
        let no_id = json!({
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-29T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd"
        });
        let err = writer.append(asserter, &no_id).unwrap_err();
        assert!(
            err.to_string().contains("@id"),
            "error should mention @id, got: {}",
            err
        );

        // Missing @type.
        let no_type = json!({
            "@id": "synthesist:claim/abc",
            "prov:generatedAtTime": "2026-05-29T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:user:local:agd"
        });
        let err = writer.append(asserter, &no_type).unwrap_err();
        assert!(
            err.to_string().contains("@type"),
            "error should mention @type, got: {}",
            err
        );

        // Missing prov:generatedAtTime.
        let no_time = json!({
            "@id": "synthesist:claim/abc",
            "@type": "synthesist:Task",
            "prov:wasAttributedTo": "asserter:user:local:agd"
        });
        let err = writer.append(asserter, &no_time).unwrap_err();
        assert!(
            err.to_string().contains("prov:generatedAtTime"),
            "error should mention prov:generatedAtTime, got: {}",
            err
        );

        // Missing prov:wasAttributedTo.
        let no_attr = json!({
            "@id": "synthesist:claim/abc",
            "@type": "synthesist:Task",
            "prov:generatedAtTime": "2026-05-29T00:00:00.000Z"
        });
        let err = writer.append(asserter, &no_attr).unwrap_err();
        assert!(
            err.to_string().contains("prov:wasAttributedTo"),
            "error should mention prov:wasAttributedTo, got: {}",
            err
        );
    }

    // -- Supplementary: non-object rejects cleanly --
    #[test]
    fn append_rejects_non_object() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        let err = writer
            .append("user:local:agd", &json!([1, 2, 3]))
            .unwrap_err();
        assert!(
            err.to_string().contains("JSON object"),
            "expected 'JSON object' in error, got: {}",
            err
        );
    }

    // -- Supplementary: dir_name_for_asserter mapping --
    #[test]
    fn dir_name_colon_to_hyphen() {
        assert_eq!(
            dir_name_for_asserter("user:local:agd").unwrap(),
            "user-local-agd"
        );
        assert_eq!(
            dir_name_for_asserter("user:local:agd:edc-bootstrap").unwrap(),
            "user-local-agd-edc-bootstrap"
        );
        assert_eq!(
            dir_name_for_asserter("agent:claude-opus-4-7:sess-abc").unwrap(),
            "agent-claude-opus-4-7-sess-abc"
        );
        // No colons in input: unchanged.
        assert_eq!(dir_name_for_asserter("bootstrap").unwrap(), "bootstrap");
    }

    // -- Security: path-unsafe asserters are rejected, not mapped --
    #[test]
    fn dir_name_rejects_path_traversal() {
        // A raw `..` token.
        assert!(dir_name_for_asserter("..").is_err());
        // Forward / backslash separators anywhere in the string.
        assert!(dir_name_for_asserter("user:local:../../etc").is_err());
        assert!(dir_name_for_asserter("user:local:a/b").is_err());
        assert!(dir_name_for_asserter("user:local:a\\b").is_err());
        // A `..` segment hiding between colons.
        assert!(dir_name_for_asserter("user:..:agd").is_err());
        // NUL and control characters.
        assert!(dir_name_for_asserter("user:local:a\0b").is_err());
        assert!(dir_name_for_asserter("user:local:a\nb").is_err());
        // Empty string.
        assert!(dir_name_for_asserter("").is_err());
        // Sanity: a safe value still maps.
        assert_eq!(
            dir_name_for_asserter("user:local:agd").unwrap(),
            "user-local-agd"
        );
    }

    // -- Security: append refuses a path-unsafe asserter and writes
    //    nothing outside the claims directory. --
    #[test]
    fn append_rejects_path_unsafe_asserter_and_writes_nothing_outside() {
        let tmp = TempDir::new().unwrap();
        let claims = tmp.path().join("claims");
        fs::create_dir_all(&claims).unwrap();
        let outside = tmp.path().join("outside-marker");

        let writer = LogWriter::new(&claims).unwrap();
        let doc = make_claim("synthesist:claim/deadbeef", "asserter:user:local:agd");

        // `user:local:../../outside-marker` would, under the old
        // colon-only mapping, join to a path escaping `claims/`.
        let malicious = "user:local:../../outside-marker";
        let err = writer.append(malicious, &doc).unwrap_err();
        assert!(
            err.to_string().contains("path-unsafe") || err.to_string().contains("refusing"),
            "expected a path-unsafe rejection, got: {err}"
        );

        // Nothing was written anywhere outside claims/.
        assert!(
            !outside.exists(),
            "a file was created outside the claims dir: {}",
            outside.display()
        );
        // And the claims dir holds no stray asserter directories.
        let entries: Vec<_> = fs::read_dir(&claims)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            entries.is_empty(),
            "claims dir should be empty after a rejected append, found {} entries",
            entries.len()
        );
    }

    // -- Supplementary: trailing newline on every line --
    #[test]
    fn log_file_has_trailing_newline() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        let doc = make_claim("synthesist:claim/aabbccdd", "asserter:user:local:agd");
        writer.append("user:local:agd", &doc).unwrap();

        let log_path = tmp.path().join("user-local-agd").join("log.jsonl");
        let raw = fs::read(&log_path).unwrap();
        assert_eq!(
            raw.last().copied(),
            Some(b'\n'),
            "log file must end with a newline"
        );
    }

    // -- Crash recovery: a torn trailing line (writer killed mid-write)
    //    is terminated, not glued onto, and readers report it as one
    //    malformed line exactly as they do any unparseable line. --
    #[test]
    fn append_after_torn_tail_does_not_glue_onto_fragment() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("user-local-agd");
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("log.jsonl");
        let good = serde_json::to_string(&make_claim(
            "synthesist:claim/before",
            "asserter:user:local:agd",
        ))
        .unwrap();
        let full = serde_json::to_string(&make_claim(
            "synthesist:claim/torn",
            "asserter:user:local:agd",
        ))
        .unwrap();
        let fragment = &full[..full.len() / 2];
        fs::write(&log_path, format!("{good}\n{fragment}")).unwrap();

        // Readers before recovery: one good claim, one error.
        let before: Vec<Result<Claim>> =
            LogReader::new(tmp.path()).unwrap().iter_claims().collect();
        assert_eq!(before.len(), 2);
        assert!(before[0].is_ok());
        assert!(before[1].is_err(), "torn fragment must read as malformed");

        let writer = LogWriter::new(tmp.path()).unwrap();
        writer
            .append(
                "user:local:agd",
                &make_claim("synthesist:claim/after", "asserter:user:local:agd"),
            )
            .unwrap();

        let raw = fs::read_to_string(&log_path).unwrap();
        // Bytes before the append are untouched; the append is pure.
        assert!(raw.starts_with(&format!("{good}\n{fragment}\n")), "{raw}");
        assert!(raw.ends_with('\n'));
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines, vec![good.as_str(), fragment, lines[2]]);
        let after: Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(after["@id"], "synthesist:claim/after");

        // Readers after recovery: good, error (the fragment), good.
        let results: Vec<Result<Claim>> =
            LogReader::new(tmp.path()).unwrap().iter_claims().collect();
        assert_eq!(results.len(), 3);
        assert_eq!(
            results[0].as_ref().unwrap().id.as_str(),
            "synthesist:claim/before"
        );
        assert!(results[1].is_err());
        assert_eq!(
            results[2].as_ref().unwrap().id.as_str(),
            "synthesist:claim/after"
        );
    }

    // -- A complete claim missing only its final newline (hand edit)
    //    survives: it is terminated and still parses. --
    #[test]
    fn append_after_unterminated_complete_line_keeps_it() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("user-local-agd");
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("log.jsonl");
        let whole = serde_json::to_string(&make_claim(
            "synthesist:claim/no-newline",
            "asserter:user:local:agd",
        ))
        .unwrap();
        fs::write(&log_path, &whole).unwrap();

        LogWriter::new(tmp.path())
            .unwrap()
            .append(
                "user:local:agd",
                &make_claim("synthesist:claim/next", "asserter:user:local:agd"),
            )
            .unwrap();

        let ids: Vec<String> = LogReader::new(tmp.path())
            .unwrap()
            .iter_claims()
            .map(|r| r.unwrap().id.0)
            .collect();
        assert_eq!(
            ids,
            vec!["synthesist:claim/no-newline", "synthesist:claim/next"]
        );
    }

    // -- A leftover `log.jsonl.tmp` from an older binary (which appended
    //    via temp+rename) is ignored by the writer and every reader, and
    //    left in place (an old binary may still be using it). --
    #[test]
    fn leftover_tmp_file_is_ignored_and_untouched() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        writer
            .append(
                "user:local:agd",
                &make_claim("synthesist:claim/one", "asserter:user:local:agd"),
            )
            .unwrap();
        let dir = tmp.path().join("user-local-agd");
        let stale = dir.join("log.jsonl.tmp");
        let junk = "{\"half a snapshot\n{ not json at all";
        fs::write(&stale, junk).unwrap();

        writer
            .append(
                "user:local:agd",
                &make_claim("synthesist:claim/two", "asserter:user:local:agd"),
            )
            .unwrap();

        assert_eq!(fs::read_to_string(&stale).unwrap(), junk);
        let raw = fs::read_to_string(dir.join("log.jsonl")).unwrap();
        assert_eq!(raw.lines().count(), 2);
        let ids: Vec<String> = LogReader::new(tmp.path())
            .unwrap()
            .iter_claims()
            .map(|r| r.unwrap().id.0)
            .collect();
        assert_eq!(ids, vec!["synthesist:claim/one", "synthesist:claim/two"]);
    }

    // -- No dedupe: appending an already-present @id writes it again,
    //    as the temp+rename writer did. Dedup is the reader's job. --
    #[test]
    fn append_does_not_dedupe_repeated_id() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();
        let doc = make_claim("synthesist:claim/same", "asserter:user:local:agd");
        writer.append("user:local:agd", &doc).unwrap();
        writer.append("user:local:agd", &doc).unwrap();
        let raw = fs::read_to_string(tmp.path().join("user-local-agd/log.jsonl")).unwrap();
        assert_eq!(raw.lines().count(), 2);
    }

    // -- Threads in one process each appending through their own
    //    writer: flock is per open file, so they serialize too. --
    #[test]
    fn concurrent_threads_keep_every_line() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let root = root.clone();
                std::thread::spawn(move || {
                    let w = LogWriter::new(&root).unwrap();
                    for i in 0..40 {
                        let id = format!("synthesist:claim/t{t}-{i}");
                        w.append(
                            "user:local:agd",
                            &make_claim(&id, "asserter:user:local:agd"),
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let mut ids: Vec<String> = LogReader::new(&root)
            .unwrap()
            .iter_claims()
            .map(|r| r.unwrap().id.0)
            .collect();
        assert_eq!(ids.len(), 320);
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 320);
    }

    // -- A reader that opens a log while a writer holds the lock mid-line
    //    waits for the line to finish instead of reading half of it. The
    //    "writer" here is driven by hand so the half-written state is
    //    deterministic. --
    #[cfg(unix)]
    #[test]
    fn reader_never_sees_a_partial_line_from_a_live_writer() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        let writer = LogWriter::new(&root).unwrap();
        writer
            .append(
                "user:local:agd",
                &make_claim("synthesist:claim/first", "asserter:user:local:agd"),
            )
            .unwrap();
        let log_path = root.join("user-local-agd/log.jsonl");
        let line = serde_json::to_string(&make_claim(
            "synthesist:claim/second",
            "asserter:user:local:agd",
        ))
        .unwrap()
            + "\n";

        let mut f = open_locked(&log_path).unwrap();
        let (half, rest) = line.as_bytes().split_at(line.len() / 2);
        f.write_all(half).unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        let r_root = root.clone();
        let reader = std::thread::spawn(move || {
            tx.send(()).unwrap();
            LogReader::new(&r_root)
                .unwrap()
                .iter_claims()
                .map(|r| r.map(|c| c.id.0))
                .collect::<Vec<_>>()
        });
        rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        f.write_all(rest).unwrap();
        drop(f); // releases the lock

        let got = reader.join().unwrap();
        let ids: Vec<String> = got
            .into_iter()
            .map(|r| r.expect("reader saw a partial line"))
            .collect();
        assert_eq!(
            ids,
            vec!["synthesist:claim/first", "synthesist:claim/second"]
        );
    }

    // -- Supplementary: new on non-existent dir fails gracefully --
    #[test]
    fn new_on_missing_dir_errors() {
        let result = LogWriter::new(Path::new("/tmp/nonexistent-nomograph-test-xyz-99999"));
        assert!(result.is_err(), "should error if claims_dir does not exist");
    }

    // -- Supplementary: ClaimId display and as_str --
    #[test]
    fn claim_id_display() {
        let id = ClaimId("synthesist:claim/abc".to_owned());
        assert_eq!(id.as_str(), "synthesist:claim/abc");
        assert_eq!(id.to_string(), "synthesist:claim/abc");
    }

    //
    // LogReader tests (T1.3).
    //

    fn write_log_line(path: &Path, doc: &Value) {
        use std::io::Write;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        let bytes = serde_json::to_vec(doc).unwrap();
        file.write_all(&bytes).unwrap();
        file.write_all(b"\n").unwrap();
    }

    #[test]
    fn reader_yields_50_claims_across_3_asserters() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        for i in 0..20 {
            let doc = make_claim(
                &format!("synthesist:claim/a{:02}", i),
                "asserter:user:local:agd",
            );
            writer.append("user:local:agd", &doc).unwrap();
        }
        for i in 0..15 {
            let doc = make_claim(
                &format!("synthesist:claim/b{:02}", i),
                "asserter:user:local:jkolb",
            );
            writer.append("user:local:jkolb", &doc).unwrap();
        }
        for i in 0..15 {
            let doc = make_claim(
                &format!("synthesist:claim/c{:02}", i),
                "asserter:agent:claude:sess1",
            );
            writer.append("agent:claude:sess1", &doc).unwrap();
        }

        let reader = LogReader::new(tmp.path()).unwrap();
        let mut ids: Vec<String> = Vec::new();
        for item in reader.iter_claims() {
            let claim = item.unwrap();
            ids.push(claim.id.as_str().to_string());
        }

        assert_eq!(ids.len(), 50);

        // Verify no duplicates.
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 50);
    }

    #[test]
    fn reader_includes_genesis_first() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        // Write a genesis claim manually.
        let genesis = json!({
            "@context": "https://nomograph.org/v3/context.jsonld",
            "@id": "nomograph:claim/genesis",
            "@type": "nomograph:Genesis",
            "prov:generatedAtTime": "2026-01-01T00:00:00.000Z",
            "prov:wasAttributedTo": "asserter:bootstrap"
        });
        write_log_line(&tmp.path().join("genesis.jsonld"), &genesis);

        // Write some normal claims.
        for i in 0..3 {
            let doc = make_claim(
                &format!("synthesist:claim/n{}", i),
                "asserter:user:local:agd",
            );
            writer.append("user:local:agd", &doc).unwrap();
        }

        let reader = LogReader::new(tmp.path()).unwrap();
        let first = reader.iter_claims().next().unwrap().unwrap();
        assert_eq!(first.id.as_str(), "nomograph:claim/genesis");
    }

    #[test]
    fn reader_on_empty_dir_yields_zero_claims() {
        let tmp = TempDir::new().unwrap();
        let reader = LogReader::new(tmp.path()).unwrap();
        let count = reader.iter_claims().count();
        assert_eq!(count, 0);
    }

    #[test]
    fn reader_on_missing_dir_yields_zero_claims() {
        let tmp = TempDir::new().unwrap();
        let missing = tmp.path().join("does-not-exist");
        let reader = LogReader::new(&missing).unwrap();
        let count = reader.iter_claims().count();
        assert_eq!(count, 0);
    }

    #[test]
    fn reader_continues_past_malformed_line() {
        let tmp = TempDir::new().unwrap();

        // Manually write a log with one good line, one bad line,
        // one good line.
        let asserter_dir = tmp.path().join("user-local-agd");
        std::fs::create_dir_all(&asserter_dir).unwrap();
        let log_path = asserter_dir.join("log.jsonl");
        let good_a = serde_json::to_string(&make_claim(
            "synthesist:claim/good_a",
            "asserter:user:local:agd",
        ))
        .unwrap();
        let good_b = serde_json::to_string(&make_claim(
            "synthesist:claim/good_b",
            "asserter:user:local:agd",
        ))
        .unwrap();
        let content = format!("{}\n{{ this is not valid json\n{}\n", good_a, good_b);
        std::fs::write(&log_path, content).unwrap();

        let reader = LogReader::new(tmp.path()).unwrap();
        let results: Vec<Result<Claim>> = reader.iter_claims().collect();

        // 3 results: good, error, good.
        assert_eq!(results.len(), 3);
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
        assert!(results[2].is_ok());
    }

    #[test]
    fn reader_skips_blank_lines() {
        let tmp = TempDir::new().unwrap();
        let asserter_dir = tmp.path().join("user-local-agd");
        std::fs::create_dir_all(&asserter_dir).unwrap();
        let log_path = asserter_dir.join("log.jsonl");
        let good =
            serde_json::to_string(&make_claim("synthesist:claim/x", "asserter:user:local:agd"))
                .unwrap();
        // Empty line at the top, then a good claim, then an empty line.
        let content = format!("\n{}\n\n", good);
        std::fs::write(&log_path, content).unwrap();

        let reader = LogReader::new(tmp.path()).unwrap();
        let count = reader.iter_claims().filter(|r| r.is_ok()).count();
        assert_eq!(count, 1);
    }

    #[test]
    fn reader_skips_underscore_prefixed_dirs() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        // Create a fake _view and _telemetry dir with bogus log files.
        std::fs::create_dir_all(tmp.path().join("_view")).unwrap();
        std::fs::write(tmp.path().join("_view/log.jsonl"), "garbage\n").unwrap();
        std::fs::create_dir_all(tmp.path().join("_telemetry")).unwrap();
        std::fs::write(tmp.path().join("_telemetry/log.jsonl"), "also garbage\n").unwrap();

        // Write a real claim.
        let doc = make_claim("synthesist:claim/real", "asserter:user:local:agd");
        writer.append("user:local:agd", &doc).unwrap();

        let reader = LogReader::new(tmp.path()).unwrap();
        let results: Vec<_> = reader.iter_claims().collect();
        assert_eq!(results.len(), 1, "_view and _telemetry should be skipped");
    }

    #[test]
    fn reader_orders_asserters_lexicographically() {
        let tmp = TempDir::new().unwrap();
        let writer = LogWriter::new(tmp.path()).unwrap();

        // Append in NON-lexicographic order.
        let doc_z = make_claim("synthesist:claim/from_zulu", "asserter:user:local:zulu");
        writer.append("user:local:zulu", &doc_z).unwrap();

        let doc_a = make_claim("synthesist:claim/from_alpha", "asserter:user:local:alpha");
        writer.append("user:local:alpha", &doc_a).unwrap();

        let doc_m = make_claim("synthesist:claim/from_mike", "asserter:user:local:mike");
        writer.append("user:local:mike", &doc_m).unwrap();

        let reader = LogReader::new(tmp.path()).unwrap();
        let ids: Vec<String> = reader
            .iter_claims()
            .filter_map(|r| r.ok())
            .map(|c| c.id.as_str().to_string())
            .collect();

        // Alpha < mike < zulu lexicographically.
        assert_eq!(
            ids,
            vec![
                "synthesist:claim/from_alpha",
                "synthesist:claim/from_mike",
                "synthesist:claim/from_zulu",
            ]
        );
    }
}
