#!/usr/bin/env bash
#
# Regenerate the fixture estate in this directory.
#
# The estate must be written by synthesist 3.0.0, the last release that
# accepted the writes below. Later releases refuse them, which is the
# point: tests/integration.rs uses this estate to check that history
# written under the lax rules stays readable and that `check` warns
# about it.
#
# Usage: generate.sh /path/to/synthesist-3.0.0
#
# What the estate contains (tree k, spec k/s, session s1):
#   t1  pending -> done                 (never claimed)
#   t2  pending -> in_progress -> done -> cancelled
#   t3  claimed and completed while its dependency t4 was pending
#   t4  pending
#   t5  pending -> in_progress -> done  (legal)
#   t6  pending -> in_progress, owned by s1
#   ghost/none t1, ghost/none discovery  (tree `ghost` never created)
#   k/nospec discovery                   (spec `k/nospec` never created)

set -euo pipefail

SYN="${1:?usage: generate.sh /path/to/synthesist-3.0.0}"
[ "$("$SYN" --version)" = "synthesist 3.0.0" ] || {
  echo "need synthesist 3.0.0, got: $("$SYN" --version)" >&2
  exit 1
}

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

unset SYNTHESIST_DIR SYNTHESIST_SESSION SYNTHESIST_MANIFEST
export SYNTHESIST_OFFLINE=1
# The asserter directory is derived from $USER; keep it machine-neutral.
export USER=legacy

s() { "$SYN" --data-dir "$WORK" --session s1 --force "$@" > /dev/null; }

"$SYN" --data-dir "$WORK" init > /dev/null
"$SYN" --data-dir "$WORK" session start s1 > /dev/null
s phase set plan
s tree add k --description "legacy tree"
s spec add k/s --goal "legacy spec"

s task add k/s "completed without being claimed"
s task done k/s t1

s task add k/s "cancelled after completion"
s task claim k/s t2
s task done k/s t2
s task cancel k/s t2 --reason "changed our minds"

s task add k/s "done before its dependency" --depends-on t4
s task add k/s "the dependency"
s task claim k/s t3
s task done k/s t3

s task add k/s "ordinary task"
s task claim k/s t5
s task done k/s t5

s task add k/s "still in progress"
s task claim k/s t6

s task add ghost/none "task under a tree that does not exist"
s discovery add ghost/none --finding "discovery under a tree that does not exist" --date 2026-12-08
s discovery add k/nospec --finding "discovery under a spec that does not exist" --date 2026-12-08

rm -rf "$HERE/claims"
mkdir -p "$HERE/claims"
for log in "$WORK"/claims/*/log.jsonl; do
  dir="$HERE/claims/$(basename "$(dirname "$log")")"
  mkdir -p "$dir"
  cp "$log" "$dir/log.jsonl"
done
echo "fixture written to $HERE/claims"
