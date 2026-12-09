# Sync Architecture

`nomograph-claim` stores state as a set of per-asserter append-only
JSON-LD logs under a visible `claims/` directory. Each writer owns one
log; the union of all logs is the source of truth. Sync is plain git:
peers exchange logs by pulling and pushing a shared repository. There is
no server and no realtime relay.

Related reading:

- [`IDENTITY.md`](./IDENTITY.md) for the v0.1 asserter trust model.
- [`synthesist/MIGRATION-v2-to-v3.md`](https://gitlab.com/nomograph/synthesist/-/blob/main/MIGRATION-v2-to-v3.md)
  for how existing v2 projects move onto this substrate.

## What lives under `claims/`

```text
claims/
  <asserter>/log.jsonl   per-writer append-only JSON-LD log (tracked)
  config.toml            schema version, project metadata (tracked)
  _index.gamma           redb gamma index, disposable cache (gitignored)
  _index.gamma.lock      index update/rebuild lock (gitignored)
  _index.gamma.tmp-*     index rebuild or copy in progress (gitignored)
```

The per-asserter logs and `config.toml` are git-tracked. `_index.gamma`
is a local derived cache and is never committed. (The index name is
synthesist's; binaries up to synthesist 3.0.1 used `_view.gamma`.)

## Why per-asserter logs sync cleanly

Each writer appends only to `claims/<asserter>/log.jsonl`, the log keyed
to its own asserter id. Two collaborators writing at the same time touch
two different files, so a `git pull` brings in the other writer's log
without a textual conflict and without a merge engine. There is no CRDT
reconciliation step and no per-field merge: append-only logs in disjoint
files compose by union.

`git push` is not a commit of intent. It replicates the claims you have
already asserted locally so other peers can pull them.

## Heads-driven index updates

The gamma index (`claims/_index.gamma`) is a derived projection of the log
union. It is brought current only when the logs change, detected by a per-log
signal stored in the index: each log's indexed length and blake3 prefix
hash plus its file metadata (length, mtime, ctime, inode). A log whose
metadata is unchanged is not read; any other log is hashed to tell
"unchanged", "appended" and "rewritten" apart (see `heads.rs`).

1. **Git fetch and merge.** `git pull` brings in every new and extended
   `claims/<asserter>/log.jsonl` that landed while you were away. These
   are just files on disk; no claims are loaded yet.
2. **Index sync.** The next read invocation compares the logs with the
   signal recorded in the index. Logs that were only extended or are
   new (what a fast-forward pull or a local write produces) are
   indexed from where the index stopped: only the new lines are read
   (an update). A log that was removed or rewritten (a rebase, a
   checkout of an older commit, a hand edit) makes it rebuild the index
   from the full log union. When nothing changed, the cached index is
   reused.

An update yields exactly the index a full rebuild would: the index is
a function of the set of log lines (the last line for an `@id` in log
order wins), not of the order they were indexed in. A trailing line
without its newline (a write in progress, or one torn by a crash) is
indexed only if it parses as a claim, and is re-read on the next update,
so it is never indexed half-written and never lost once completed.

The index is disposable: deleting `_index.gamma` forces a clean rebuild
from the logs on the next read. Final query state depends only on the
set of logs present, never on pull order.

## Many processes, one checkout

Several agents commonly run commands at the same time in one checkout,
each command its own process. The index is shared between them:

- Every process opens the index read-only (shared locks), so reads run
  in parallel and never wait for each other.
- A process that finds the index stale takes the lock
  (`_index.gamma.lock`), re-checks, and either reuses an index another
  process brought current while it waited, or updates it (indexing only
  the appended lines: in place for a large index, on a copy renamed
  over it for a small one), or rebuilds it into a temp file renamed
  over it. Commands already reading keep reading their consistent
  snapshot; the next command sees the new state.
- A command never answers from an index older than the logs it could
  see when it started, so after `task done` returns, the next command
  in any process sees it.
- Waiting is bounded: after 30 s without progress (env
  `NOMOGRAPH_INDEX_WAIT_MS`) a command fails with an error naming the
  lock and its holder instead of hanging.

Writers never wait for readers: an append takes only its own log's
lock.

## Two-person git workflow

The canonical multi-user setup is two or more people sharing one git
repository, each with a distinct asserter id:

1. Each person works locally, appending to their own
   `claims/<asserter>/log.jsonl`.
2. At a natural breakpoint they `git pull` to receive peers' logs and
   `git push` to publish their own.
3. The next read on each machine indexes the peers' new lines (or
   rebuilds, if a log was rewritten), so everyone converges on the same
   query state.

Because writers never share a log file, pulls are conflict-free at the
git layer for claim content. The only conflicts git can surface are on
shared non-log files (e.g. `config.toml`), resolved the ordinary way.

## Conflicts in the claim graph

A *claim-graph* conflict is distinct from a git conflict. Two writers
can each supersede the same claim with a different successor. Both
supersession edges land cleanly on pull (different logs), and the index
then shows two rival "current" claims. Surface these with:

```bash
synthesist conflicts
```

which lists every claim with an unresolved supersession fan-out and
prompts the operator to append a fresh claim superseding both rivals.

## What NOT to put in the claim log

The substrate is for structured work claims. It is not an arbitrary
key-value store and not a blob store. Do not append:

- **Secrets.** Logs replicate to every peer with repository access. That
  is the wrong blast radius for credentials; use a secret manager.
- **Large binary blobs.** Images, PDFs, datasets, model weights. The
  index reads every log line on a rebuild, so big blobs slow every
  rebuild for every peer. Reference them by URL or content hash and
  store the bytes elsewhere.
- **Ephemeral conversation state.** A claim is asserted forever. Use a
  scratchpad, not the log, for thinking out loud.

If the thing you are storing is not a typed assertion that a tool will
later read to make a decision, it does not belong in the log.
