# nomograph-claim

Bi-temporal claim substrate. Rust library (`[lib]`-only) shared across
the nomograph estate: `claim`, `synthesist`, `lattice`.

## Source of Truth

All design decisions are locked in the keaton repo:

- `keaton/research/graph-primitive/BUILDING.md` -- decisions D1 through D20,
  claim schema (16 types), file naming, asserter format.
- `keaton/research/graph-primitive/BUILDING-lever-principles.md` -- LLM
  correctness checklist that every Rust module must satisfy.
- `keaton/research/graph-primitive/BUILDING-pipeline-catalog.md` -- CI
  pipeline include block (pasted verbatim; do not modify).

Read these before making design decisions. If a rule here contradicts
BUILDING.md, BUILDING.md wins. If a code-style rule here contradicts
BUILDING-lever-principles.md, lever wins.

## Build

```
cargo build                 # dev build
cargo build --release       # release build
cargo test                  # unit + integration tests
cargo clippy -- -D warnings # lint; zero warnings tolerated
cargo doc --no-deps         # local docs; no broken intradoc links
```

`nomograph-claim` is a `[lib]`-only crate; it ships no binary. The
consuming modules (synthesist, lattice) own the CLI surface.

## Storage Contract

The substrate owns a visible `claims/` directory at project root (D3).
Each writer appends JSON-LD documents to its own log; the union of those
logs is the source of truth. The gamma typed-query index is a disposable
local cache rebuilt from the union.

| File | Tracked | Purpose |
|------|---------|---------|
| `claims/<asserter>/log.jsonl` | yes | Per-asserter append-only JSON-LD log |
| `claims/config.toml` | yes | Schema version |
| `claims/_view2.gamma` | no | redb gamma index (disposable cache) |
| `claims/_view2.gamma.lock` | no | update/rebuild lock (flock), holder stamp |
| `claims/_view2.gamma.tmp-*` | no | rebuild or copy-update in progress (or crashed) |

The index file name is the consumer's choice (synthesist passes
`_view2.gamma`; binaries up to synthesist 3.0.1 used `_view.gamma`
with exclusive opens, and the new name keeps them apart). The lock and
temp names derive from it.

Never read or write these files outside the `log` and `gamma` modules.
Consumers route through the public API.

## Concurrency (gamma index)

Several processes (5-7 agents, each command a process) use one index.
The protocol lives in `gamma_shared`; summary:

- **Reads share.** The published index is opened with redb's
  `ReadOnlyDatabase` in the `SingleWriter` concurrency mode
  (`gamma_file::shared_builder`): shared byte-range locks, readers
  never block each other, and each read transaction pins a snapshot
  while the next one sees the latest commit. A `Gamma` pins one read
  transaction per handle (until `sync`), so its queries agree. Without
  byte-range locks (redb `Unsupported`) readers open in the default
  exclusive mode and nothing is written in place.
- **Updates and rebuilds serialise on `<index>.lock`** (exclusive
  `flock` via `filelock`).
- **Rebuild** (a log removed/rewritten, no usable index): build into a
  temp file, close the writable handle, reopen the temp READ-ONLY and
  rename it over the index (`gamma_file::build_and_publish`).
- **Update** (logs only appended/added; `gamma_ingest::apply`): index
  only the new lines. Index <= `COPY_MAX_BYTES` (24 MiB, env
  `NOMOGRAPH_INDEX_COPY_MAX`): copy through the page cache, update the
  copy, one fsync, rename (`gamma_file::copy_and_publish`). Larger: one
  `SingleWriter` write transaction IN PLACE on the published file
  (~7 fsyncs whatever the size). Equal to a full rebuild by
  construction (`gamma_ingest` docs) and by the differential test
  (`tests/gamma_incremental.rs`).
- **Order of a call** (`gamma_shared::open_current`): (1) open
  read-only, check the per-log signal; current -> serve. (2) Otherwise
  stat-only snapshot of log lengths, wait for the lock, reopen and
  serve if the index now covers the snapshot (no herd). (3) Otherwise
  update if the change set is appends only, else (or if the update
  refuses) rebuild; release the lock.
- **Staleness guarantee:** every served handle was checked against the
  logs after the call began, or was built/updated from records read
  after it began; a write that returned before a command started is
  visible to that command.
- **Crashes:** a dead rebuild/copy leaves a temp file (swept later);
  a dead in-place update leaves the file unclean with no live writer,
  which every open reports as `RepairAborted` -> `Unusable` -> rebuild.
- **Refreshed records** (racy-window logs re-confirmed by content) are
  written back only when the re-read logs total >= 1 MiB (a write costs
  fsyncs), by a path that try-locks the lock and the writer slot and
  never waits.
- **Waits** are bounded by `NOMOGRAPH_INDEX_WAIT_MS` (default 30 s); the
  lock deadline restarts whenever the holder stamp changes.
- `meta.format = INDEX_FORMAT` (`gamma-shared-2`) must match or the
  index is rebuilt.
- `NOMOGRAPH_INDEX_TRACE=1`: stderr lines `nomograph-index: rebuild|
  update|reuse|refresh pid=...` (tests count them).
- Non-Unix: the lock is a no-op (duplicate rebuilds possible, each
  publishes a complete index by rename; a second in-place writer is
  refused by redb's writer slot and falls back to a rebuild; on Windows
  a rename over an index another process has open fails with an
  error).

## Module Responsibilities

- `claim` -- claim struct, id hash, supersession helpers.
- `log` -- `LogWriter` / `LogReader` over `claims/<asserter>/log.jsonl`.
  Appends one JSON-LD doc per line with a single `O_APPEND` write under
  a per-log `flock` (`filelock`), so concurrent writers to one log are
  safe; a torn trailing line is terminated, never glued onto. The v3
  write/read surface.
- `filelock` -- private `flock(2)` wrapper used by `log` and by the
  gamma rebuild lock.
- `gamma_shared` -- the multi-process protocol for the on-disk index:
  shared read-only opens, the lock, bounded waits, herd avoidance,
  update method choice, best-effort record refresh (see Concurrency).
- `gamma_ingest` -- the derivation: lines -> tables (`fill` for a
  rebuild, `apply` for appended lines), positions for last-wins.
- `gamma_file` -- build a fresh index (or update a copy) in a temp file
  and publish it by rename; the shared open mode; sweep temp files left
  by crashed builds.
- `gamma` -- `Gamma`, the redb-backed POS/PSO typed-query index. A
  derived projection of the log union; rebuilt when `heads` shows the
  logs changed. Replaces the v2 SQLite view and the v3-alpha Oxigraph
  engine.
- `heads` -- staleness signal: a per-log record (indexed length,
  blake3 prefix hash, file metadata) stored in the index, so
  `Gamma::sync` skips a rebuild when the logs are unchanged and can
  report which logs were added, removed, rewritten or appended to.
- `jsonld` -- the compact JSON-LD on-disk form: base @context body,
  envelope helpers, asserter-IRI handling.
- `asserter` -- asserter id parsing and the per-asserter directory name
  derivation.
- `prov` -- PROV envelope predicates (generatedAtTime, wasAttributedTo,
  wasRevisionOf, parentAsserter).
- `ontology` -- substrate vocabulary constants (prefixes, predicate
  IRIs).
- `store` -- v2-READ shim only. The legacy Automerge `Store` survives so
  `synthesist migrate v2-to-v3` can drain old `claims/changes/*.amc`
  trees; `open` + `load_claims` is the primary surface, with
  `init`/`append` retained to build migration fixtures. Not part of the
  v3 runtime path.
- `error` -- `thiserror`-derived `Error` + `Result`.

## Conventions

- **Errors**: `thiserror::Error` in the library; `anyhow::Error` only
  inside the `bin/` entrypoint. Error messages are single-line and name
  the next action. No trailing periods.
- **Docs**: every public item carries a `///` summary. Non-trivial
  items carry a doctest. Every module top opens with `//!`.
- **Tests**: unit tests in-file under `#[cfg(test)]`. Integration tests
  in `tests/` use only the public API.
- **Property tests** are required for: content hash stability (reorder
  fields -> same hash), merge commutativity (`merge(a,b) == merge(b,a)`),
  E2EE round-trip (`decrypt(encrypt(x, k), k) == x`), supersession-chain
  well-formedness, view-rebuild determinism.
- **No `unwrap` / `expect`** outside tests unless a comment justifies it.
- **No TODO** without a date + owner + tracking issue.
- **File size**: keep each file focused, one concern per file.

## CLI Shape

`nomograph-claim` exposes no binary; it is a library. The substrate
verbs are public API on the `log`, `gamma`, and `claim` modules:

- append a typed claim -- `log::LogWriter`
- read current state / walk a supersession chain -- `log::LogReader`
  plus the `gamma` index
- rebuild the typed-query projection -- `gamma::Gamma::sync` (driven by
  the `heads` staleness signal)

Consuming modules (synthesist) map their own subcommands onto this API.
Do not add public surface without updating BUILDING.md first.

Public surface added by the shared index (to be recorded in BUILDING.md,
which lives in the keaton repo and is not part of this checkout):
`gamma::INDEX_FORMAT` (currently `"gamma-shared-2"`, the index format
marker stored in `meta`; an index with another value is rebuilt, bump it
on an incompatible table-layout or protocol change) and the environment
variables `NOMOGRAPH_INDEX_WAIT_MS` (wait bound in ms, default 30000),
`NOMOGRAPH_INDEX_TRACE` (any value other than empty or `0` prints one
stderr line per rebuild, update, reuse and record refresh) and
`NOMOGRAPH_INDEX_COPY_MAX` (bytes, default 25165824 = 24 MiB; an index at
or below it is updated on a copy renamed over it, larger in place; `0`
always in place).

## Release Checklist

Before tagging:

1. `cargo build --release && cargo test && cargo clippy -- -D warnings`
2. Push to main -- CI pipeline green
3. README.md, CHANGELOG.md, CLAUDE.md reflect the release
4. `git tag -a vX.Y.Z -m "release notes"` -- annotated tag only
5. `git push --tags` -- wait for tag pipeline
6. `glab release create vX.Y.Z --notes "release notes"`

Never tag before CI passes. Never tag with stale documentation.
