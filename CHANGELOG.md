# Changelog

## [Unreleased]

Substrate fixes for several agents running synthesist at once in one
checkout. No CLI change and no change to the claim-log format.

### Fixed
- **Concurrent commands no longer fail with "Database already open".**
  Every command used to open the gamma index exclusively, so with 7
  agents working at once 108 of 126 commands failed, and every command
  failed while one long-lived process held the index. Readers now open
  the index read-only and share it; a stale index is rebuilt by one
  process (serialised by `claims/_index.gamma.lock`) while the others
  wait for it and reuse it; a rebuild publishes by rename, so it never
  waits for readers and readers never wait for it. A command never
  answers from an index older than the logs it could see when it
  started. Waits are bounded: after 30 s without progress (env
  `NOMOGRAPH_INDEX_WAIT_MS`) a command fails with an error naming the
  lock and its holder.
- **Concurrent appends to one log no longer lose lines.** An append
  rewrote the whole log through a shared temp file with no lock; it is
  now one `O_APPEND` write under a per-log `flock`, and a line torn by
  a killed writer is never glued onto. Appends no longer cost time
  proportional to the log size.
- **Edits that keep a log's line count are noticed.** The staleness
  signal was per-log line counts, so a checkout, rebase or hand repair
  that kept the count served a stale index. The index now stores a
  per-log record (length, blake3 prefix hash, file metadata) and
  re-reads a log only when its metadata moved; warm checks read no log
  bytes.
- **The index no longer grows.** A rebuild cleared and refilled the
  index in place, so the file only grew (large estate: 285 MB to
  911 MB over 10 write+read cycles). A rebuild now writes a fresh file
  and renames it over the index.
- **A write no longer makes the next read rebuild the whole index.**
  When the logs were only appended to or added (a local write, a
  fast-forward pull), the next read indexes just the new lines; the
  result is the index a full rebuild would produce (checked by a
  seeded differential test). Large estate (38k claims, 285 MB index):
  first read after a one-claim write 2.5 s -> 0.5 s (a warm read is
  0.44 s); small estate 35 ms -> 21 ms (warm 8 ms). Seven agents at
  once on the large estate: command p50 2.0 s -> 0.14 s, p95 6.3 s ->
  0.6 s, storm wall time 50 s -> 5.5 s, no rebuilds.
  A removed or rewritten log (rebase, checkout, hand edit) still
  rebuilds. Small indexes (up to 24 MiB, env
  `NOMOGRAPH_INDEX_COPY_MAX`) are updated on a copy renamed over the
  index; larger ones in place, in one redb transaction that readers in
  other processes share.

### Documentation
- **Performance and size claims corrected.** The 3.0.0 "Performance"
  note below ("flat 20-40 ms", "~60 ms" rebuild, "corpus-decoupled")
  described a 1.5K-claim corpus and does not hold at scale. Measured on
  a large synthetic estate (2,300 logs, 38,453 claims, 50 MB of logs;
  Linux, btrfs, NVMe, release build): index 285 MB and stable, cold
  build about 1.8 s, warm `status` about 0.45 s, first read after a
  one-claim write about 0.46 s. The "348x" v2-to-v3 size ratio in the
  migration guide (and 378x / ~700x in proposal 002) covers git-tracked
  bytes only; the shipped format measured 223x on the reference corpus,
  and the local index is roughly 5 to 6 times the size of the logs.
  README, migration guide, source comments and skill text were updated.
- Platforms: developed and tested on Linux only; macOS is untested.
  Run one synthesist version per checkout (older binaries append
  without the lock).

### Changed
- The index file is now `claims/_index.gamma` (plus `.lock` and
  `.tmp-*` rebuild files, all gitignored). Binaries up to 3.1.0 keep
  using `claims/_view.gamma` with exclusive opens and in-place
  rebuilds; the new protocol uses its own file so old and new binaries
  in one checkout never touch the same index. Delete `_view.gamma`
  once no older binary runs in the checkout.
- `NOMOGRAPH_INDEX_TRACE=1` prints one stderr line per index rebuild,
  update, reuse and record refresh.

### Library (`nomograph-claim`)
- `Gamma::open` returns a shared read-only handle; on-disk `sync` goes
  through the same shared protocol. `Gamma::log_changes` /
  `heads::changes` expose the per-log change set (added, removed,
  rewritten, appended-from-offset) for incremental indexing.
- `gamma::INDEX_FORMAT` (`gamma-shared-2`) is recorded in every index;
  an index without it is rebuilt, never served.
- `Gamma::sync` updates instead of rebuilding when logs were only
  appended to or added (`claims_loaded` then counts the new lines). An
  on-disk `Gamma` pins one read snapshot for all its queries until the
  next `sync`.

## [3.1.0] - 2026-12-22

The CLI now enforces the task lifecycle, claim preconditions, acceptance
criteria and phase rules that its skill file has always described. 3.0.0
accepted most of these writes silently, so **agents and scripts that
relied on the lax behaviour will see new errors.** Each rule below lists
its escape hatch. The on-disk claim format is unchanged, and the rules
apply to new writes only: estates written by 3.0.0 stay readable, and
`synthesist check` reports their leftovers as warnings.

### Upgrading

Nothing has to be migrated, and old history is never rejected. After
upgrading, run `synthesist check`: each warning says whether it needs
action and what to run. `synthesist check --help` lists every state an
older estate can be in and the way out; the skill carries the same
table under "Working on an estate written before these rules". When a
command is refused, the error names the legal next step.

A script that never ran `synthesist init` and relied on another command
creating `claims/` must now run it first, in the directory that should
hold the estate. Running it again there changes nothing. Running it in a
subdirectory of an existing estate is refused; commands run there already
use the parent's estate, so the script does not need it.

### Newly enforced

- **Task status transitions.** Every writing task command now checks the
  status it acts on. `done` and `cancelled` are final.

  | Command | Accepted from | Result |
  |---|---|---|
  | `task claim` | pending | in_progress |
  | `task done` | in_progress | done |
  | `task reset` | in_progress, blocked, waiting | pending (owner cleared) |
  | `task block` | pending, in_progress, waiting | blocked |
  | `task wait` | pending, in_progress, blocked | waiting |
  | `task cancel` | pending, in_progress, blocked, waiting | cancelled |
  | `task update`, `task acceptance` | pending, in_progress, blocked, waiting | unchanged |

  Previously `done`, `block`, `wait` and `cancel` were accepted from any
  status. Escape hatch: none; `--force` does not override the table. To
  leave `blocked` or `waiting`, use `task reset`. To redo finished work,
  add a new task.
- **Dependencies on claim.** `task claim` is refused while any dependency
  is not done, and names each one with its status. A cancelled or
  nonexistent dependency counts as unmet. Escape hatch: none; finish the
  dependencies or change them with `task update --depends-on` (in PLAN or
  REPLAN).
- **Human gate on claim.** Claiming a task with `gate=human` requires
  `--approved-by <name>`, which is stored on the task as
  `gate_approved_by`. Escape hatch: none; `--force` does not override it.
- **Task ownership.** `done`, `block`, `wait`, `cancel`, `update`,
  `acceptance` and `reset` on a task owned by another session are refused.
  Escape hatch: `--force` takes the task over and makes the caller its
  owner. Tasks with no recorded owner are not restricted.
- **Acceptance criteria.** `task done` runs every criterion's verify
  command and refuses to complete the task if any fails. **This includes
  criteria written under 3.0.x, which never ran: whatever text is stored
  as the verify command is now handed to `sh`, with the caller's
  credentials, in the caller's directory.** Review them before the first
  `task done`; `check` lists open tasks whose verify command is not a
  command on this machine (`acceptance_not_a_command`), and `task
  acceptance <tree/spec> <id> --clear` removes a task's criteria so they
  can be rewritten. Commands run with
  `sh -c` in the directory the CLI was invoked from, with stdin closed and
  a per-command timeout (600 seconds by default). All criteria run, and
  the error lists every failure with its exit status and the tail of its
  output. 3.0.0 never ran them. Escape hatches: `--verify-timeout
  <seconds>` raises the limit; `--skip-verify` completes the task without
  running anything and records `verify_skipped: true` on it. `--force`
  does not skip verification.
- **AGREE cannot be skipped.** A session that has never set a phase is in
  ORIENT, so its first transition must be `orient -> plan`; previously it
  could jump straight to any phase. Escape hatch: `--force` still
  overrides transition validation, except into EXECUTE, which is entered
  only from AGREE or REFLECT.
- **Per-phase writes.** `task done` is accepted only in EXECUTE (was also
  REFLECT and REPLAN). `task update` and `task acceptance` are accepted
  only in PLAN and REPLAN (were also EXECUTE and REFLECT), because they
  change the agreed plan. `task add` and `task cancel` are likewise
  accepted only in PLAN and REPLAN (were also REFLECT): REFLECT can return
  straight to EXECUTE, so a plan change made there skipped AGREE. Escape
  hatch: `--force`.
- **Parents must exist.** `spec add`, `task add`, `discovery add`,
  `outcome add` and `campaign add` are refused when the tree does not
  exist or is closed, or the spec does not exist. `campaign add --backlog`
  needs only an open tree. Escape hatch: none; create the parent first.
  An estate whose claims sit under a tree with no Tree claim must run
  `tree add` once before its next add.
- **Sessions must be started and open.** Every attributed write is
  refused unless its session was started with `session start` and has not
  been closed. 3.0.0 accepted any string as `--session`, including one
  never started, one already closed, and the empty string. A session
  belongs to the user who started it (its asserter is
  `user:local:<user>:<id>`), so another user reusing the id must start it
  too. `session start` is refused for an id the same user already has
  open, and `session close` is refused while the session owns in-progress
  tasks. Reads need no session. Escape hatch: none; run `session start`.
  A closed session can be started again.
- **A name is added once.** `tree add` for an existing tree name and
  `spec add` for an existing spec are refused; 3.0.0 appended a second
  live head. A closed tree keeps its name and cannot be re-added.
  Escape hatch: none; use `spec update`, `tree reopen`, or another name.
- **Dependencies are validated when written.** `task add --depends-on`
  and `task update --depends-on` refuse an id that does not exist in the
  spec, the task's own id, and any edge that would close a cycle (the
  loop is printed). 3.0.0 checked this on `update` only. Escape hatch:
  none.
- **Links must resolve.** `outcome add --linked-spec` must name another
  existing spec (`<tree>/<id>`; a bare id means the same tree). Each
  `campaign add --blocked-by` id must be an existing spec or campaign
  entry of the same tree. Escape hatch: none; create the target first.
- **Resetting another session's tasks is a takeover.** `task reset
  --owned-by <session>` replaces the subcommand's own `--session` flag,
  which collided with the global one, so recovery claims were written
  as, and phase-gated on, the dead session. The reset is now recorded
  under the caller. Escape hatch: `--force`, required when the tasks
  belong to another session.
- **Only `init` creates an estate.** Almost every other command, reads
  included, created `./claims/` when it found no estate, which left stray
  estates in arbitrary directories and on feature branches. None of them
  creates anything now, and those that need an estate, `session start`
  included, fail with `no synthesist estate found`. Escape hatch: run
  `synthesist init` once where the estate should live, or name an
  existing one with `--data-dir` or `SYNTHESIST_DIR`.
- **`init` does not nest estates by accident.** `init` in a directory
  whose parent (at any level) already has a `claims/` directory is
  refused and names it; it used to create a second estate, which then
  received every later write made from there. `init` in the estate's own
  directory still succeeds and changes nothing. Escape hatch: if the
  directory it names is not this project's estate (3.0 left stray ones
  behind), or you want a separate estate, name the directory, as in
  `synthesist --data-dir . init`.

### Fixed

- `migrate status`, `migrate run` and `migrate v2-to-v3` ignored
  `--data-dir` and `SYNTHESIST_DIR` and worked on the current directory,
  so a migration aimed at one estate could run against another, and a
  `--data-dir` that did not exist was not reported. They now use the same
  estate as every other command, which also means they find it from a
  subdirectory, and a named directory without an estate is an error.
  With none named and none found, `migrate status` still reports a fresh
  store.
- `tree add --status` printed the status without saving it. It accepts
  `active` (the default) and `closed`, stores what it prints, and refuses
  any other value.
- `overlay run` ignored `SYNTHESIST_DIR` when it was set in the
  environment, and `jig` used the current directory when `SYNTHESIST_DIR`
  named a directory without an estate. That is now an error, for `jig
  aggregate` too; with no directory named and no estate found it still
  prints an empty table.
- `session list` printed the caller's user name in `asserter_base` for
  every session. It now prints the asserter that started the session.
- Using a session id that another user started was refused as "never
  started". The refusal now names who started it.

- Task properties were lost on every later write. `acceptance`, `owner`,
  `wait_reason`, `failure_note` and `reset_reason` were dropped by the
  next command that touched the task, which is why acceptance criteria
  never ran. `spec update` likewise dropped `agree_snapshot`. All stored
  properties are now carried through. Specs pinned under 3.0.0 have
  likely lost their snapshot and need `spec update --agree-snapshot`
  again.
- `task reset <tree/spec> <id>` was unreachable and returned
  `{"reset":[]}`; it now resets that task. A bare `task reset` still
  resets every in-progress task the calling session owns.
- `plan-at-risk` flagged every plan as soon as work started, once per
  earlier spec version. It now compares the plan fields (summary,
  description, depends_on, files, gate, acceptance) of each pinned task
  with its live successor and reports one hit per task that changed, was
  cancelled, or was added after agreement. Hit `detail` gains `reason`,
  `task_id`, `changed_fields` and `tree`.
- `task ready` never set `plan_at_risk` on its results; it does now.
- `task list --active` and `--human` were parsed and ignored. `--active`
  hides cancelled tasks; `--human` prints a text table.
- REPORT refused every write, including the closing `discovery add` the
  skill file's worked example ends with. REPORT now accepts `discovery
  add` and `spec update`.
- `outcome add` was refused in ORIENT, AGREE and REPORT despite being
  documented as phase-exempt; it is now accepted in every phase.

### Added

- `task claim --approved-by <name>`, `task done --verify-timeout
  <seconds>` and `task reset --owned-by <session>`.
- `tree reopen <name>` reopens a closed tree. A closed tree accepts no
  new specs or tasks, and until now nothing could undo a close.
- `task separate <tree/spec> <id>` gives each live head of one task id
  its own id. Two writers who add a task to the same spec before seeing
  each other's log both get the same id, and commands reached only one
  of the two tasks. The oldest keeps the id; nothing is merged. `check`
  reports these as `duplicate_head`. `tree reopen` and `task separate`
  are recovery commands and stay available under every surface.
- `task acceptance <tree/spec> <id> --clear` removes every criterion
  from a task. Until now criteria could only be added.
- Duplicate live heads can be collapsed. `spec update` on a spec that
  was added more than once starts from the newest head, supersedes all
  of them, and reports `collapsed_heads`; on such a spec it needs no
  field. An extra tree head is closed
  with `tree close <name> --start-id <id>`; `check` prints the command.
- `task show` and `task list` print `owner`, `acceptance`, `wait_reason`,
  `failure_note`, `reset_reason`, `gate_approved_by` and
  `verify_skipped`; `spec show` prints `agree_snapshot`.
- Task properties `gate_approved_by` and `verify_skipped`, both declared
  in the SHACL document.
- `task done` prints a `verification` array with the result of each
  criterion.
- `synthesist check` warnings for history the current rules would refuse:
  `illegal_transition`, `done_with_unmet_dependencies`, `dependency_cycle`,
  `orphan_tree`, `orphan_spec`, `duplicate_head`, `unstarted_session` and
  `dangling_link`. They do not fail the check. `abandoned_task` reports
  in-progress tasks whose owning session is not open,
  `cancelled_dependency` an open task that depends on a cancelled one,
  `unowned_task` an in-progress task with no owner (any session may
  complete it), and `acceptance_not_a_command` a verify command that
  would fail as "command not found".
- Every `check` warning carries `needs_action` and an `action` saying
  what to do, and `check` prints a per-kind `summary`. `status` lists the
  warnings that block work under `needs_attention`. `synthesist check
  --help` and the skill print the same guide: each state an older estate
  can be in, and the way out.
- `synthesist graph`: read-only projection of the whole estate as one
  JSON document (`synthesist.graph/1`) for visual renderers and agents.
  Nodes for trees, specs and tasks (discoveries with
  `--include discoveries`) carry status, readiness, gating, blockers and
  full-task-set rollups; edges cover `contains`, `depends_on`
  (prerequisite -> dependent), `superseded_by` and `blocked_by`. Filters
  (`--tree`, `--spec`, `--task-status`, `--spec-status`, `--ready`,
  `--gated`) keep one-hop neighbours as ghosts (`--no-ghosts` drops
  them); `--search` highlights or filters by case-insensitive
  substring. Dirty data is surfaced, not hidden: duplicate live heads
  (`conflict` / `duplicate`), implicit specs and trees, dangling
  dependencies, dependency cycles and unparseable log lines. Reads the
  logs directly: no session, no phase gate, no gamma index, no writes.
  Registered as a non-baseline surface key (added to `sparql-exposed`
  and `overlay-first-class`).

  `--output FILE` (`-o`) writes any format to a file and prints a JSON
  receipt; `--open` then opens it with the default application. The
  page is static by design: there is no server.

  Renderers: `--format html` writes one self-contained offline page
  (no network requests, restrictive Content-Security-Policy, document
  inlined as escaped JSON; implies `--detail`) with an Overview of spec
  cards and status roll-up bars that expand into each spec's task DAG,
  and a left-to-right Layered DAG; search with highlight and
  hide-non-matches (findings counted separately), task- and
  spec-status filters, a detail panel, dark mode, and status shown by
  glyph and border style as well as colour. Page
  assets live in `assets/graph/` and are embedded at build time.

  Filters AND: `--search-mode filter` only narrows what the other
  filters kept, and requires `--search`. An explicit `--tree` /
  `--spec` includes a closed tree. The same claim `@id` read twice is
  one claim, not a conflict; duplicate live heads compare
  `prov:generatedAtTime` as instants. A log that cannot be opened or
  read is counted in `estate.unreadable_logs` and the other logs are
  still read.

  `graph` never creates anything: with no estate it fails with a
  prescriptive error.

### Changed

- Error text. Lifecycle errors now name the task path, its current
  state, and what would be accepted, for example ``task k/s/t1 is done;
  `task cancel` is accepted only from: pending, in_progress, blocked,
  waiting.`` Phase violations read ``phase violation (plan): `task claim`
  is not accepted in PLAN; it is accepted in: execute.`` Scripts that
  matched the old strings (`status is ...; cannot claim (must be
  pending)`, `no writes allowed in REPORT phase`, `acceptance check
  failed: ...`) must be updated.
- Every refusal says what to do next. A status refusal prints the
  commands that lead there (``To get there, run `synthesist task reset
  k/s t1`, then `synthesist task claim k/s t1`; then run `task done`
  again.``). A phase refusal prints the legal sequence of phases (`Legal
  path: orient -> plan -> agree -> execute`) and says when it passes
  through the human's approval. An ownership refusal says whether the
  owning session is still open, closed, or was never started. The
  human-gate refusal tells the agent to stop and ask.
- `synthesist skill` describes the enforced rules: the per-phase write
  table, what `--force` does and does not override, a new Task Lifecycle
  section (transitions, claim preconditions, ownership, acceptance), the
  session rules, and the `check` warnings. Its worked example and error
  examples are now run against the binary by the test suite.
- Bulk `task reset` output is `{reset, owned_by, reset_by}`; the `session`
  key is gone, and each reset task carries `previous_owner`.
- `task reset --session <id>` no longer selects whose tasks to reset. It
  is now only the global flag: it runs the reset as that session.

## [3.0.1] - 2026-12-09

Security and dependency maintenance. No CLI changes and no change to
the on-disk claim-log format; upgrading from 3.0.0 is a drop-in binary
swap, and existing `claims/_view.gamma` caches open unchanged.

### Security
- `serde_json` 1.0.154 -> 1.0.157, fixing RUSTSEC-2026-0649
  (deserializing `RawValue` from a map skipped JSON validation) and
  RUSTSEC-2026-0650 (parsing a `Value` from untrusted input could
  overflow the stack). Synthesist parses claim logs exchanged between
  peers, so treat the 3.0.0 binaries as affected and upgrade.
- Removed `chrono`, flagged unmaintained by RUSTSEC-2026-0543. All
  timestamp handling now uses `time`, which the binary already
  depended on. `pin-project-lite` moves off a yanked release.

### Changed
- `redb` 4 -> 5 for the gamma index. The gamma tables use none of the
  types whose encoding changed in redb 5, so an index written by 3.0.0
  is read as-is.
- Written timestamps keep the exact `YYYY-MM-DDTHH:MM:SS.mmmZ` form,
  and claim ids are unchanged (they hash integer epoch milliseconds).
- Routine dependency and CI updates (clap, blake3, toml, thiserror,
  flate2, automerge 0.12, pipeline component v5.15.2, alpine 3.25).

### Library (`nomograph-claim`)
- The deprecated v2-read `Claim` struct's `valid_from`, `valid_until`
  and `asserted_at` fields are now `time::OffsetDateTime` (previously
  `chrono::DateTime<Utc>`). Code that reads or constructs these fields
  must switch types. They still serialize as RFC 3339 strings and
  still deserialize payloads written by 3.0.0.

## [3.0.0] - 2026-08-03

General availability. The rc.1-rc.3 cycle validated the v2-to-v3
migration end to end against real production estates (#11); this
release has no functional changes beyond rc.3 -- dependency updates and
CI/supply-chain hardening only (Renovate lock-file maintenance, the
fail-closed automerge gate, and secret-verdict blocking secret
detection). The CLI surface and on-disk claim-log format are now
frozen for the v3 line. Ships signed release binaries for macOS
ARM64, Linux amd64, and Linux ARM64.

## [3.0.0-rc.3] - 2026-06-17

Makes the v2-to-v3 migration safely validatable against a real estate before
any write -- the de-risk for the #11 re-test on a live `.amc` estate.

### Fixed
- `migrate v2-to-v3 --dry-run` (and `migrate run --dry-run`) now performs a
  REAL non-destructive validation. Previously it short-circuited to a
  chain-plan print and returned before ever opening the store -- it never
  loaded a claim or reported a count. It now routes through the same
  `apply_chain` path as a real run with `dry_run` set: it opens the v2 store,
  loads and translates every claim (exercising the real-`.amc`-only paths --
  `Store::open`, `load_claims`, asserter normalization) and reports
  `artifacts_touched` + `notes`, while writing NOTHING (no backup, no logs, no
  `_schema.json`). Verified on the compacted (#11-shape) fixture: dry-run
  reports the same counts the real run does, leaving the estate byte-identical.

### Changed
- `--dry-run` output shape: the old `{"plan": [...]}` field is replaced by
  `{"steps": [...], "next_actions": [...]}`, matching the real-run shape (each
  step carries `artifacts_touched` and `notes`). Scripts that parsed the old
  `plan` array must read `steps` instead.
- The `Migration::run` trait now documents the contract that an implementation
  MUST honor `opts.dry_run` (write nothing when set); `apply_chain` documents
  that multi-step dry-runs do not reproduce intermediate `_schema.json` state.

## [3.0.0-rc.2] - 2026-06-03

Migration infrastructure. rc.1 shipped a v2-to-v3 migration that did not
work on real production estates (issue #11). rc.2 rebuilds it as proper
infrastructure and validates it end to end against a real 9530-claim
estate: imported 9530, skipped 0, zero dangling supersedes.

### Fixed

- Detection (#11): rc.1 gated v2 detection on `claims/changes/` existing,
  so a compacted production estate (`genesis.amc` + `snapshot.amc` +
  `config.toml` `schema_version = "0.1"`, no `changes/`) was misreported
  as "fresh" and refused migration. Detection now keys on
  `claims/genesis.amc`, which is universal across compacted and
  with-changes shapes.
- Interrupted-migration recoverability: completion is signalled by
  `claims/_schema.json` (written only after a full run), not by the mere
  presence of a per-asserter log, so a migration killed mid-run is
  re-runnable instead of wedged at "fresh".
- Import of v2.5.x exports: `synthesist import` accepts the v2.5.x export
  shape (top-level `version: "2"`, flat rows) in addition to v3 JSON-LD,
  and re-mints ids with a supersedes remap so supersession chains keep a
  single live head.
- Lossless legacy-asserter normalization (migration/import only; the
  strict live-write parser is unchanged): a 2-segment legacy asserter
  (`user:migration-v1-v2`, an artifact of an earlier v1-to-v2 migration)
  defaults its missing scope to `local`; a path-unsafe segment (a `/` in
  a session) is neutralized in-tree rather than dropped. Without this a
  real estate lost 631 of 9530 claims and broke 148 supersession chains.

### Added

- Canonical on-disk schema id `3.0.0`, tracking the storage format rather
  than the binary release tag.
- Forward-extensible migration chain: the runner plans and applies a
  multi-step chain, advancing `claims/_schema.json` through each
  intermediate version, resumable after an interrupted step.
- Real-shape migration test corpus: compacted, with-changes, and v2.5.x
  export fixtures plus a legacy-asserter export, covering both the import
  and migration RUN paths.

### Schema version

The on-disk schema id is `3.0.0`. This intentionally differs from the
binary release tag (`3.0.0-rc.2`): the schema id tracks the storage
format and does not carry a `-rc`/`-pre` suffix.

## [3.0.0-rc.1] - 2026-06-02

v3-native release. Synthesist drops the v2 `.amc` substrate entirely
and runs directly on the v3 JSON-LD log plus the redb-backed "gamma"
typed-query index. There is no more dual-write: every claim is written
once, to the per-asserter log; every read is a typed gamma query, with
no SPARQL in the runtime. `ClaimType` and per-type validation now live
in synthesist (the substrate is vocabulary-agnostic), and the
`nomograph-workflow` crate is gone -- the estate publishes two crates
(`claim`, `synthesist`), not three.

This release forked off the v2 line before 2.5.2 shipped: 2.5.2
delivered Linux ARM64 on the v2 line, and pre.1 carries that platform
support forward (macOS ARM + Linux ARM64).

### Upgrading from v2.5.x

After migration the operator has a v3-only synthesist: per-asserter
`claims/<asserter>/log.jsonl` logs as the source of truth and a
disposable redb gamma index (`claims/_view.gamma`) as the rebuildable
read cache. The v2 `.amc` write path is gone; `claims/changes/*.amc`
stop being written. A minimal v2-read shim in `nomograph-claim`
remains so `synthesist migrate v2-to-v3` can read an old `.amc`
estate. See `MIGRATION-v2-to-v3.md` for the step-by-step playbook
(backup, dry-run, verify, rollback).

### Added

- **v3-native `SynthStore`.** Writes go to the per-asserter JSON-LD
  log; reads go through typed helpers over the gamma index (live
  heads, live tasks, session openers, dangling supersedes, diamond
  conflicts, plan-at-risk, counts). No `.amc` write, no SPARQL.
- **Gamma typed-query surface.** The runtime reads via the redb
  gamma index (`nomograph_claim::gamma`). The index is a disposable,
  gitignored, on-disk redb FILE (`claims/_view.gamma`) rebuilt from
  the per-asserter log union, heads-keyed; deleting it costs only a
  one-time rebuild.
- **`ClaimType` + per-type validation moved in.** The synthesist
  vocabulary and its strict-on-write per-type validators now live in
  synthesist (`src/claim_type.rs`, `src/schema/*`). `nomograph-claim`
  is vocabulary-agnostic and stores any well-formed claim.
- **Engineered migrations module.** `src/migrations/` houses the
  forward-only `synthesist migrate v2-to-v3` path (a standalone
  binary in v2.5, now in-tree). It uses the v2-read shim to drain an
  existing `.amc` estate into v3 logs.
- **`synthesist emit-shacl` binary.** Emits the embedded nomograph
  base ontology as SHACL Turtle to stdout. Useful for external
  validator tooling and as a documentation artifact. The shapes are
  schema-stable as of pre.1; format stability across pre releases is
  not guaranteed.
- **Manifest runtime dispatch is now wired (`surface` command +
  active-manifest filtering).** Surface manifests no longer govern
  only skill emission: they gate the runtime. Filtering is OPT-IN.
  When nothing is configured, the DEFAULT is the full v3 surface:
  every command, including overlay/jig, is available and nothing is
  rejected. A surface restricts the runtime only when one is
  explicitly selected; `surface use <name>` opts into a curated or
  restricted surface (`baseline-v25`, `pruned`, `overlay-first-class`,
  `sparql-exposed`, `composite-commands`). When a surface IS active, a
  command it does not permit is rejected before dispatch with a
  prescriptive message and exit code 2 (the typed enum dispatch is
  untouched -- this is a parse-then-filter rejection layer, not a
  dispatch rewrite). The active surface resolves by precedence:
  `--manifest <name-or-path>` one-shot override > `SYNTHESIST_MANIFEST`
  env > a sticky per-estate setting (`claims/_config/active-surface`,
  written by `surface use`) > nothing (unfiltered, full surface).
  Builtin manifests (`surface/*.toml`) are embedded in the binary, so
  `surface use <name>` works from a shipped binary with no source
  tree. New `surface` command: `surface use <name>` persists the
  active manifest, `surface list` lists the builtins and marks which
  is active (or none, with `filtering: false`), `surface show` reports
  the active manifest and its enabled command keys (or the full
  surface with `filtering: false` when unconfigured). `surface` and
  `version` (and `init`/`skill`) are always permitted, so a
  restrictive surface can never lock an operator out.

### Removed

- **Oxigraph / SPARQL runtime.** The Oxigraph graph view and the
  `synthesist query --sparql` ad-hoc query subcommand are retired.
  Reads run as typed gamma queries instead.
- **`synthesist claims compact`.** The `.amc` compaction command is
  retired; there is no `.amc` log to compact.
- **`synthesist sql`.** The SQLite-projection query command is
  retired along with the v2 projection it queried.
- **`synthesist serve` dashboard.** The serve dashboard is retired.
- **`nomograph-workflow` crate.** The workflow crate is dropped; its
  leaf helpers and the `Phase` enum fold into synthesist. The estate
  now publishes two crates (`claim`, `synthesist`) instead of three.
- **v2 `.amc` dual-write.** Synthesist no longer writes `.amc` change
  files; `claims/changes/` is no longer produced.

### Performance

- **Warm reads are flat and corpus-decoupled.** (Correction: this
  holds only for the 1.5K-claim corpus measured; on a 38k-claim estate
  a warm read takes about 0.45 s and a cold index build about 1.8 s.
  See Unreleased, Documentation.) Measured release
  build, fresh process, 1.5K-claim corpus: `status`, `task ready`,
  `conflicts`, `check`, and `overlay` all return in a flat 20-40 ms,
  independent of corpus size. A cold rebuild of the gamma index is a
  one-time ~60 ms. The old Oxigraph path reparsed a ~2 MB N-Quads
  snapshot on every process, i.e. O(corpus) on each invocation.

### Operator notes

- **`init` now honors `--data-dir` / `SYNTHESIST_DIR`.** `synthesist
  init` previously ignored the override and always initialized
  `<cwd>/claims`. It now resolves the estate root the same way every
  other command does and creates `<root>/claims` at the requested
  location (it does not walk up to an ancestor `claims/`). No-flag
  behavior (init at the cwd) is unchanged.
- **Pin the agree snapshot before `phase set agree`.** Run
  `synthesist spec update --agree-snapshot` to pin the snapshot in
  PLAN before transitioning to AGREE. The AGREE phase forbids writes,
  so the snapshot must be in place beforehand.
- **Platforms.** macOS ARM and Linux ARM64 are supported.

## [2.5.1] (unreleased)

### Fixed

- **ci: bump `tool-rust` to v4.1.10**. The v4.1.10 release of the
  pipeline component fixes a `registry-coherence` gate bug where
  the runner's cached `.git/` directory carried tags that had
  been deleted on origin, causing the gate to read a stale
  "highest tag" and fail the tag pipeline. Synthesist's v2.5.0
  tag pipeline tripped this; v2.5.1 is the first release with
  the fixed gate. No code or behavior change in this version
  beyond the CI reference.

## [2.5.0] (unreleased)

Shape conformity pass. The v2 phase doctrine (per-session, not a
global singleton) was half-implemented in 2.4.x: sessionless
`phase set` and `phase show` silently fell back to a sentinel
session called `"global-migrated"`, and `synthesist status`
reported a single estate-wide `phase` field that grabbed the
latest Phase claim across all sessions. The mismatch between
documented intent and runtime behavior produced two visible
papercuts: (a) `synthesist claims compact` rejected its
canonical worked-example invocation because it was wrongly
gated as a write that needed `--session` and a writeable phase
([#8](https://gitlab.com/nomograph/synthesist/-/issues/8) by
[Josh Meekhof](https://gitlab.com/jmeekhof)), and (b) the
top-level `phase` in `status` could mislead callers about the
state of their own work. v2.5.0 closes both holes by treating
phase as truly per-session and by exempting substrate-maintenance
operations from attribution gates.

### Upgrading from v2.4.x

This release tightens two contracts that were ambiguous in
2.4.x. Two changes can affect callers:

1. **`synthesist phase set` and `synthesist phase show` now
   require an explicit session.** Pass `--session=<id>` or set
   `SYNTHESIST_SESSION=<id>` in the environment. There is no
   estate-wide phase fallback. Sessionless invocations error
   with a discoverable message that points at `synthesist
   session start <id>`, the env var, and `synthesist status`
   (which lists every live session's phase). Migrated v1 phase
   data still lives under the `"global-migrated"` synthetic
   session id; recover it with
   `synthesist phase show --session=global-migrated` if needed.

2. **`synthesist status` no longer emits a top-level `phase`
   field.** Each entry in `sessions[]` now carries its own
   `phase` (defaulting to `"orient"` when no Phase claim has
   been recorded for the session). Tooling that read
   `status.phase` should switch to iterating `status.sessions[]`
   and reading per-entry `phase`. Within the nomograph estate
   no internal consumers parsed the dropped field.

`claims compact` no longer requires `--session` or `--force`.
The canonical worked-example invocation in `synthesist skill`
now matches the binary.

### Closed

- [#8](https://gitlab.com/nomograph/synthesist/-/issues/8) —
  `claims compact` requires `--session` and `--force` from
  ORIENT, contradicting the substrate-maintenance framing in
  `synthesist skill`. Reported by Josh Meekhof. Path A
  resolution as suggested in the issue: substrate maintenance
  operations record no attribution, so they are exempt from
  both the session-required gate and the phase gate.

### Changed

- **Phase is honestly per-session.** Removed the
  `GLOBAL_SESSION_ID` fallback in
  `nomograph_workflow::phase::check_phase` and in
  `synthesist`'s `cmd_phase`. The constant remains in the
  workflow crate, renamed to `MIGRATED_V1_SESSION_ID` to reflect
  its sole remaining role: marking the synthetic session id
  used by the v1 → v2 migrator. New sessionless `phase set` /
  `phase show` calls fail fast with a discoverable error.
- **`synthesist status` exposes phase per session.** Top-level
  `phase` field removed. Each `sessions[]` entry carries
  `phase`. The serve dashboard renderer for Phase claims now
  reads the correct prop names (`name`, `session_id`); prior
  versions silently rendered empty values.
- **Substrate maintenance is sessionless.** `claims compact`,
  `outcome list`, `tree show`, and the existing list/show
  family are unified under a single `no_attribution` gate that
  skips both the session-required check and the phase check.
  These commands appended no claims, so the gating was always
  spurious. The session-required error message has been updated
  to "session required to record attribution on this write" and
  now mentions `SYNTHESIST_SESSION`. (Incidental fix: `tree show`
  was missing from the prior list/show bucket and required
  `--session`; that asymmetry is gone.)
- **`serve` dashboard renders Phase claims correctly.** Prior
  versions read prop keys named `phase` and `session` while the
  actual claim shape uses `name` and `session_id`, so phase
  rows in the dashboard rendered as empty values. Now reads the
  correct keys.
- **`outcome add` is exempt from phase enforcement.** Recording
  an outcome captures attribution about a spec's fate
  (completed/abandoned/deferred/superseded_by); it is not a
  workflow transition. It is now writable in any phase.
- **`outcome add --status superseded_by` requires
  `--linked-spec` at clap parse time** via `required_if_eq`.
  Previously the schema validator caught the omission; the
  rejection now lands earlier with a clearer error.
### Removed

- **`synthesist campaign add --phase`.** Flag was silently
  discarded (destructured as `_phase` and never persisted). If
  per-spec phase tracking on campaigns is wanted, it should be
  designed against the schema explicitly rather than ride along
  as a no-op flag.
- **Dead `session` parameter** from read-only command bodies
  (`tree list/show`, `spec list/show`, `task list/show/ready`,
  `discovery list`, `campaign list`, `outcome list`). The
  global `--session` flag still exists for write commands;
  reads now call `discover()` directly.

### Help text

- `tree add --status` description no longer duplicates clap's
  default rendering.
- `serve --bind-all` description names the effect (allows
  external connections) rather than only "off by default".
- `claims` subcommand-group description states explicitly that
  these operate on the on-disk store and record no attribution,
  so neither `--session` nor phase gates apply.

### Breaking dependencies

- Bumps `nomograph-workflow` to `0.3.0`. Two breaking changes:
  (a) `pub const GLOBAL_SESSION_ID` is removed from the public
  surface entirely; the synthetic session id used by the v1 → v2
  migrator (`"global-migrated"`) is now a private const inside
  the migrator, the only code that writes it. Recovery from
  migrated estates still works via
  `synthesist phase show --session=global-migrated`. (b)
  `check_phase` now returns an error when called without a
  session id rather than falling back to the migrated sentinel.
  The on-disk claim format is unchanged.

## [2.4.0] (2026-04-28)

This release is a cohesive architectural pass driven by community
feedback (issues #5, #6, #7 from
[Josh Meekhof](https://gitlab.com/jmeekhof)). Rather than patch each
issue at the symptom, v2.4.0 addresses the underlying classes:
substrate type-agnosticism, single-source-of-truth schemas with
structured validation errors, a real DAG primitive and unified task
mutation surface, and operator-grade compaction tooling drawn from
Josh's reference implementation in MR !8.

### Upgrading from v2.3.x

`synthesist check` may surface schema errors against existing
claims that v2.3 accepted via `--force` overrides. The most
common case: spec claims with `status: "completed"`,
`"abandoned"`, or `"deferred"` written before v2.4.0 (when the
v2.3 CLI listed those values in `--help` despite the schema
rejecting them). The data was always wrong per the schema; v2.4.0
just stops hiding it. Two ways to clean:

1. **Preferred** — record an `Outcome` claim that captures the
   real disposition, and rewrite the spec status to `done` or
   `superseded`:
   ```sh
   synthesist outcome add <tree>/<spec> --status completed --note "..."
   synthesist --force spec update <tree>/<spec> --status done
   ```
2. **Quick** — run `synthesist --force spec update <tree>/<spec>
   --status superseded` to move the spec to a valid terminal state
   and accept the loss of disposition detail.

`synthesist check` returns non-zero on schema errors but the
estate is still usable — the errors are advisory until you choose
to clean.

### Breaking dependencies

- Bumps `nomograph-claim` to `0.2` and `nomograph-workflow` to `0.2`.
  Both crates dropped per-type validators from their public surface;
  validation responsibility now lives at the synthesist API boundary.
  The on-disk claim format is unchanged. Existing estates upgrade
  in place without migration.

### Added

- **`synthesist outcome add` and `synthesist outcome list`** — first-
  class CLI surface for the Outcome claim type. Records "what
  happened to a spec" (`completed`, `abandoned`, `deferred`,
  `superseded_by`) as a separate timestamped, asserter-attributed
  claim, distinct from Spec status (which expresses "what state the
  spec is in"). Closes the discoverability gap behind issue #6: the
  workflow that previously required disassembling the binary
  (`strings synthesist`) to find the right enum is now `synthesist
  outcome add k/spec --status completed --note "..."`.
- **`synthesist claims compact`** — physical compaction of the on-
  disk claim log. Re-encodes incremental `changes/*.amc` files into
  a single `snapshot.amc` under the substrate lock. Logical claim
  history is unchanged; the size benefit is the encoding difference
  (large estates have observed ~1300x working-tree shrink). Ships
  with `--dry-run` and `--yes` safety belts. Reference implementation
  and trial methodology by Josh Meekhof
  ([MR !8](https://gitlab.com/nomograph/synthesist/-/merge_requests/8),
  [issue #7](https://gitlab.com/nomograph/synthesist/-/issues/7));
  re-implemented here against the cohesive architectural pass.
- **`task update --depends-on`** — replace a task's dependency list
  with comma-separated IDs. Validates: no self-dependency, no
  cycles in the resulting DAG, every referenced ID exists in the
  same spec. New deps that are themselves in `cancelled` status
  surface as a JSON `warnings` field rather than blocking the
  update — the entire purpose of editing deps is to repair away from
  cancelled predecessors. Closes [issue #5](https://gitlab.com/nomograph/synthesist/-/issues/5).
- **`synthesist::schema` module** — single source of truth for every
  claim type synthesist owns (Tree, Spec, Task, Discovery, Campaign,
  Session, Phase, Outcome). Each type's enum constants are `pub
  const` slices referenced by both the validator and clap's
  `PossibleValuesParser`, so CLI-accepts-iff-schema-accepts is
  structural — drift between CLI and validator is no longer
  possible because there is only one definition.
- **`task_dag` module** — pure-function DAG operations (cycle
  detection, ready set, dependents-of, dep validation). Replaces the
  inline DFS walks that were scattered across command files. The
  same primitive serves `task ready`, `task update --depends-on`,
  and any future cross-task command (rename, split, reparent in v2.5).
- **`task_mutate` module** — unified supersession helper for task
  state transitions. Future task commands compose mutation closures
  over this helper rather than re-implementing the load-mutate-
  append pattern.
- **JSON `warnings: []` output convention** — soft warnings (e.g.
  depending on a cancelled task) surface as a structured field in
  the JSON output rather than going to stderr. Aligns with the
  documented all-output-is-JSON contract.
- **`scripts/check-symlinks.sh` + CI gate** — fails any commit that
  introduces an absolute-path symlink. Backstop against the
  `.agent/skills` recurrence class.
- **Agent-shape CI gate** via the new `agent-shape` component in
  `nomograph/pipeline@v2.6.0`. Every push runs `jig check
  --binary` to cross-reference `agent-shape.toml` against the
  built binary's `--help` surface, catching CLI drift between
  documented commands and what's actually shipped. Same drift
  class as the schema-CLI parity rule applied at the top-level
  command surface. `nomograph-jig` is now baked into the rust-cli
  image so consumers don't repeat the install on every run.
- **`CONTRIBUTING.md` back-compat policy** — three-layer policy
  (claim format strict, CLI additive within a major, library
  semver) committed to the repo.

### Fixed

- Validator errors now reach the user with structured detail
  (claim type, field name, actual value, expected enum set) instead
  of the opaque `validate claim before append`. The error chain in
  `synthesist`'s top-level handler walks every `source()` so the
  full diagnosis surfaces. The reporter on issue #6 had to run
  `strings` on the v2.1.1 binary to find the schema enums; that
  diagnostic cost should never have been necessary, and now isn't.
  See `nomograph_claim::SchemaError` for the structured variants;
  see `synthesist::schema` for how the consumer-side validator
  composes them.
- `spec update --status` rejects out-of-enum values at clap-parse
  time with a message naming the four schema-permitted values
  (`draft`, `active`, `done`, `superseded`). Issue #6's specific
  symptom (`completed` accepted by CLI, rejected by validator) is
  now a structural impossibility — both reference the same const.
- `.agent/skills` symlink is no longer git-tracked. The
  `make agent-skills-symlink` build step regenerates the relative
  form (`../.claude/skills`) on every build/install, so external
  tools that rewrite symlinks cannot commit a broken absolute
  target. The CI symlink gate enforces the rule.
- `.claude/skills/` is no longer git-tracked either, for the same
  drift class. Skills are materialized by `rune sync` from
  `nomograph/runes` (the source of truth); tracking the synced
  copy created a "rune sync" commit-class where the committed
  copy could drift between syncs. `.claude/rune.lock` (which
  pins versions) stays tracked. Aligns with the pattern rune
  itself uses.

### Changed

- The substrate crates (`nomograph-claim`, `nomograph-workflow`)
  are now type-agnostic for validation. Domain schemas live with
  their owners; substrate stores any well-formed claim regardless
  of `claim_type`. This unlocks future consumers (lattice when
  patent hold lifts; possibly others) defining their own claim
  types without coordinated substrate releases.
- `synthesist::SynthStore` now wraps `nomograph_workflow::Store`
  with a synthesist-side validating `append`. Existing call sites
  that did `store.append(...)` continue to work unchanged through
  inherent method resolution; read-only operations transparently
  delegate via `Deref`. The pre-flight validation runs on every
  append, with structured `SchemaError` propagating up the anyhow
  chain to the operator.

### Attribution

The performance analysis (`docs/perf-{baseline, hot-paths,
options-matrix, recommendation}.md`) and the compaction reference
implementation that drove this release came from Josh Meekhof. The
`claims compact` operator surface, the trial-on-a-copy methodology
that proved compaction safety, and the architectural framing that
distinguishes physical compaction from semantic GC are his work.
The deeper substrate-side performance items in his ranked
recommendation (instrumentation in `nomograph_claim::Store::open`
and `View::rebuild`; batched-write API at the workflow layer;
incremental view materialization with the correctness proof he
flagged as load-bearing) are designed and shipped together with
him in the v2.5 cycle.

## [2.3.0] (2026-04-28)

### Added

- `synthesist serve` polish for the standalone-viewer use case:
  humans landing on the dashboard cold (without an LLM session)
  can now see what's in flight at a glance.
  - "in flight" band at the top of the trees view lists the
    most-recently-active sessions with their tree/spec scope, the
    last claim's relative timestamp, claim type, and one-line
    summary. Sessions without any claims yet are excluded so the
    band only shows sessions that are actually doing something.
  - Tree summary rows roll up task status across all specs in the
    tree as colored pills (`done`, `in-flight`, `ready`, `gated`,
    `blocked`, `other`), so progress is visible without expanding.
    Spec summary rows show the same breakdown for that spec.
    `gated` distinguishes pending-but-human-gated tasks from
    pending-and-ready tasks -- both look like "pending" in raw
    status but only one is actionable for an agent.
  - Recent-activity rows now carry a tree tag inline next to the
    claim type, so cross-tree action is scannable without
    expanding the trees section.

### Changed

- Header mark renders the three dashed scales legibly. At the
  prior 22px display size with stroke-width 2.5 in a 64-unit
  viewBox, the dashed strokes rendered sub-pixel and only the
  curve was visible. Bumped display to 30px and stroke-width to
  3.5 with adjusted dasharrays so the full mark survives at small
  sizes in both light and dark themes.

## [2.2.0] (2026-04-26)

### Added

- `synthesist serve` -- local HTTP dashboard for browsing the claim
  graph in a browser. Server-rendered HTML built on axum + tokio, with
  push-based refresh via Server-Sent Events: a filesystem watcher on
  `claims/changes/` ticks the SSE stream and the page swaps in fresh
  state without reload, no timed polling. Dashboard exposes a network
  view (combined network/tree, d3-force layout) alongside the trees
  view, with a recent activity section that shows relative timestamps
  and a session claims drill-down. Persistent `<details>` open state
  survives refreshes. Design pass v1 lands the nomograph palette,
  DM Mono / DM Sans typography, the callout pattern, and the full
  nomograph mark in the header. Default bind is `127.0.0.1:5179`;
  `--bind-all` opens it for cross-machine review. Routes: `/`,
  `/api/state`, `/api/graph`, `/events`.
- `tree close <name>` closes a tree by appending a superseding claim
  with `closed: true`. Closed trees disappear from default
  `tree list` output.
- `tree list --include-closed` reveals closed trees alongside open
  ones, with their `closed: true` status.
- `tree close --start-id <hash>` and `session close --start-id <hash>`
  for disambiguation when multiple trees or sessions share the same
  name. The `start-id` is the opener claim's content-addressed hash;
  `tree list` and `session list` print it.
- Treatment v0 surface improvements driven by the jig agent-shape
  battery. `tree show <name>` prints a single tree's status,
  description, and counts. `phase get` is an alias of `phase show`.
  `spec list --tree <name>` accepts the flag form alongside the
  positional form; both shapes appeared frequently in agent
  invocations.
- `agent-shape.toml` declares `[commands].top_level` so the jig
  cross-validates the documented command surface against the binary's
  actual top-level subcommand list.

### Changed

- `hero.svg` refreshed to v2 surface: the OV-1 now describes the
  claim substrate without `lattice` references that no longer apply
  to the synthesist scope.
- `avatar.svg` lightly updated to render in IBM Plex Mono.
- Test helpers strip `SYNTHESIST_DIR` and `SYNTHESIST_SESSION` from
  the inherited environment before invoking the binary, so running
  the test suite from inside an active session no longer pollutes
  the caller's estate or causes spurious test failures.

### Fixed

- `deny.toml` allow list now includes `CC0-1.0` so cargo-deny accepts
  the `notify` crate that powers the serve dashboard's filesystem
  watcher. Without this, the audit step rejected a valid public-domain
  dedication.
- `.agent/skills` symlink rewritten as relative (`../.claude/skills`)
  so it resolves correctly when the repo is cloned to any path. The
  prior absolute target broke the cargo publish step in CI.

## [2.1.1] (2026-04-20)

### Fixed

- `--data-dir` flag and `SYNTHESIST_DIR` environment variable are
  now honored. A regression from the v2 substrate rewrite left the
  flag wired but unread: the CLI forwarded `--data-dir` into the
  env var, but the workflow crate's `Store::discover` only consulted
  cwd. Any invocation from a directory with no claim ancestry fell
  through to a silent auto-init at `cwd/claims/`, making the flag
  appear to "succeed" while never opening the intended store.
- Explicit overrides now fail loudly when the path does not exist,
  is not a directory, or has no `claims/genesis.amc`. The silent
  fresh-init path only runs for the no-override case.
- Worktrees and other detached checkouts (sibling of main, not
  descendant) can now reach a main checkout's claim store via
  `synthesist --data-dir /path/to/main status`.

### Dependencies

- `nomograph-workflow` bumped to `0.1.1` for the `Store::discover`
  fix. No API-breaking changes in either crate.

## [2.1.0] (2026-04-20)

### Added

- `synthesist conflicts` lists diamond conflicts in the claim log:
  prior claims superseded by more than one live successor. Useful
  after CRDT merge when concurrent writers have disagreed on the
  replacement for a prior claim. Resolution is to append a new claim
  that supersedes the contested pair.

### Changed

- `stakeholder`, `disposition`, `signal`, and `stance` commands now
  print a single "moved to lattice" pointer regardless of args.
  Previously, clap would reject missing required arguments before
  reaching the interceptor, yielding a confusing error rather than
  the helpful pointer.
- `moved_to_lattice` message updated to reflect that `lattice` is a
  private repository pending origination review and is not yet on
  crates.io; the text names the future install path.

### Fixed

- Skill file, README, and MIGRATION.md now show `migrate v1-to-v2`
  with its required `--from` and `--to` flags. Copying the skill
  verbatim previously produced a clap rejection.
- Removed references to a standalone `migrate-v1-to-v2` executable.
  v2.1 folded the migrator into the subcommand; no separate binary
  ships.
- Skill's `conflicts` command reference rewritten to describe actual
  output (diamond conflicts) rather than "unresolved supersessions".

## [2.0.0] (2026-04-19)

### Breaking

- Storage moved from `.synth/main.db` (SQLite) to `claims/` (claim-core
  + Automerge). The v1 database is no longer read at runtime; use the
  migration tool to port existing data.
- `session merge` / `session discard` removed. CRDT merges are
  automatic via claim-core; there is no per-session database copy to
  merge or discard.
- Stakeholder / disposition / signal / topic commands removed. These
  observation-layer concerns are now owned by
  [`lattice`](https://gitlab.com/nomograph/lattice).
- Phase is now per-session, not a global singleton. Each session
  tracks its own phase via a Phase claim.

### Added

- Multi-user workflow via the
  [`nomograph-claim`](https://gitlab.com/nomograph/claim) substrate,
  with optional end-to-end encrypted relay through
  [`beacon`](https://gitlab.com/nomograph/beacon).
- Full supersession history per field. Previous values are retained
  in the claim log; in v1 they were overwritten in place.
- `synthesist migrate v1-to-v2 --from <v1.db> --to <claims-dir>`
  ports an existing `.synth/main.db` to the new `claims/` layout,
  preserving original `created_at` timestamps as `asserted_at`. The
  earlier standalone `migrate-v1-to-v2` binary was folded into this
  subcommand in v2.1; there is no separate executable.
- `synthesist conflicts` lists diamond conflicts (same prior claim
  superseded by more than one live successor) so concurrent writers
  can resolve divergent supersession chains.

### Changed

- CLI surface preserved where possible. Minor output formatting
  differences may appear where underlying fields moved to claims
  (e.g. timestamps now render as `asserted_at`).

### Removed

- Commands: `synthesist stakeholder`, `synthesist disposition`,
  `synthesist signal`, `synthesist topic`, `synthesist stance`,
  `synthesist landscape` (replaced by equivalents in `lattice`).
- Commands: `session merge`, `session discard` (automatic in the
  CRDT model).
- The `.synth/` directory (now `claims/`).

## v1.3.0 (2026-04-18)

### Added

- `--data-dir` global CLI flag and `SYNTHESIST_DIR` environment variable
  override the parent-directory walk for locating the synthesist data
  directory. Resolution order: `--data-dir` flag > `SYNTHESIST_DIR` env
  > parent-directory walk (unchanged fallback).

  Intended use: git worktrees and other detached checkouts that have no
  `synthesist/main.db` in their ancestry but need to reach a main
  checkout's data directory. Previously required a filesystem symlink;
  the env var is the architecturally correct solution.

  Clear errors when the explicit path exists but contains no `main.db`,
  and when no data directory is found via any method.

## v1.2.1 (2026-04-10)

### Fixed

- `--version` / `-V` now works. Previously returned exit code 2 with an unhelpful
  "unexpected argument" error, breaking automated verification scripts.

## v1.0.0 (2026-04-07)

Full rewrite from Go+Dolt to Rust+SQLite. Schema stabilized for v1.0.0.

### Changed

- **Storage**: embedded Dolt replaced by SQLite via rusqlite (bundled).
  No CGo, no ICU, no system dependencies beyond a C compiler.
- **Data directory**: `.synth/` renamed to `synthesist/` (visible, full name).
- **Schema**: 30 tables reduced to 16. Literature-informed cutline defers
  14 tables pending empirical validation (see docs/architecture-v1.md).
- **CLI**: ~55 command paths reduced to ~40. Consistent `add` verb for
  creation. `tree/spec` format everywhere.
- **Sessions**: Dolt branches replaced by per-file SQLite copies with
  ATTACH-based three-way merge. PK-aware EXCEPT diffing with conflict
  detection.
- **Phase enforcement**: transitions validated (orient->plan->agree->execute).
  Cannot jump from PLAN to EXECUTE without passing through AGREE.
- **CI**: custom Go pipeline replaced by nomograph/pipeline rust-cli component.

### Added

- `task reset` command for crash recovery (orphaned in_progress tasks).
- `task show` and `task update` commands.
- `spec list` and `spec update` commands (with status and outcome fields).
- `synthesist sql` command for ad-hoc read-only queries.
- Version check against GitLab releases API.
- Session ID validation against path traversal.
- Transaction wrapping for multi-table writes (task add, disposition
  supersede, import, claim).
- Foreign key constraints and performance indexes in schema.
- 22 integration tests covering task DAG, sessions, dispositions,
  phase enforcement, security.

### Removed (deferred to future releases)

- Directions (may be redundant with dispositions)
- Influences (needs empirical evidence)
- Patterns (belongs in context files per literature)
- Retros/transforms (representation unclear)
- Propagation chains (staleness mechanism needs design)
- Archives (replaced by spec status field)
- Threads (merged into session_meta)
- Quality/validations (unimplemented in v5)

Each deferred feature has a documented re-entry criterion in
docs/architecture-v1.md.

## v5.4.0 (2026-04-07)

- `task reset`: release orphaned in_progress tasks to pending.
- Version check: JSON output with update availability from GitLab API.

## v5.3.4 and earlier

See git history for the Go+Dolt era.
