#!/usr/bin/env bash
# substrate-bench.sh: run the substrate harness and print a baseline report.
#
# Runs every substrate harness test (release build, ignored tests
# included) over a matrix of estate sizes and concurrency levels,
# collects the `SUBSTRATE_RESULT {json}` lines they print, and writes:
#
#   target/substrate-bench/results-<stamp>.jsonl   raw result lines
#   target/substrate-bench/baseline-<stamp>.json   machine info + results
#
# then prints a short human table. Tests that prove a known defect
# FAIL today; that is expected and does not stop the run.
#
# Knobs (environment):
#   SUBSTRATE_BENCH_ESTATES  estate presets        (default "small large")
#   SUBSTRATE_BENCH_NS       concurrency levels    (default "1 3 5 7")
#   SUBSTRATE_BENCH_THINK_MS storm think times     (default "0 200": burst, then
#                            agents pausing ~200 ms between commands)
#   SUBSTRATE_ROUNDS         storm rounds/worker   (default 3)
#   SUBSTRATE_CYCLES         index-growth cycles   (default 10)
#   SUBSTRATE_REPS           read-after-write reps (default 3)
#   SUBSTRATE_BENCH_TMPDIR   where estates are generated (default
#                            target/substrate-bench/tmp, i.e. the same
#                            filesystem as the checkout, not tmpfs)
#
# Every estate is synthetic and lives in a temp dir; nothing touches
# the repo's own claims/.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
out="$root/target/substrate-bench"
mkdir -p "$out"
export TMPDIR="${SUBSTRATE_BENCH_TMPDIR:-$out/tmp}"
mkdir -p "$TMPDIR"
estates="${SUBSTRATE_BENCH_ESTATES:-small large}"
ns="${SUBSTRATE_BENCH_NS:-1 3 5 7}"
thinks="${SUBSTRATE_BENCH_THINK_MS:-0 200}"
stamp=$(date -u +%Y%m%dT%H%M%SZ)
raw="$out/results-$stamp.jsonl"
: > "$raw"
unset SYNTHESIST_DIR SYNTHESIST_SESSION

command -v jq >/dev/null || { echo "substrate-bench: jq is required" >&2; exit 1; }

echo "substrate-bench: building (release)" >&2
cargo build --release --quiet
cargo test --release --quiet --no-run --test 'substrate_*' 2>/dev/null
cargo test --release --quiet --no-run -p nomograph-claim --test append_race --test heads_staleness 2>/dev/null

# run <label> <cargo test selector args...> -- <test name>; extra env via `env` prefix by caller.
run() {
  local label=$1; shift
  echo "substrate-bench: $label" >&2
  local log
  log=$(cargo test --release --quiet "$@" --include-ignored --nocapture --test-threads 1 2>&1 || true)
  local lines
  lines=$(grep -o 'SUBSTRATE_RESULT {.*}' <<<"$log" | sed 's/^SUBSTRATE_RESULT //' || true)
  if [ -z "$lines" ]; then
    echo "substrate-bench: no result from $label" >&2
    grep -E 'panicked|error' <<<"$log" | head -5 >&2 || true
    return 0
  fi
  printf '%s\n' "$lines" >> "$raw"
}

for e in $estates; do
  export SUBSTRATE_ESTATE=$e
  run "estate $e" --test substrate_estate -- --exact generated_estate_reads_back_through_cli
  for n in $ns; do
    for th in $thinks; do
      SUBSTRATE_N=$n SUBSTRATE_THINK_MS=$th run "storm $e N=$n think=${th}ms" --test substrate_storm -- --exact storm_concurrent_workers_have_no_failures
    done
  done
  run "read-after-write $e" --test substrate_read_after_write -- --exact read_after_write_is_measured
  run "index growth $e" --test substrate_index_growth -- --exact index_does_not_grow_across_rebuilds
  run "long-lived reader $e" --test substrate_long_reader -- --exact commands_succeed_while_a_reader_holds_the_index
  run "long-lived reader + writer + readers $e" --test substrate_long_reader -- --exact long_reader_with_concurrent_writer_and_readers
  for n in $ns; do
    SUBSTRATE_N=$n run "stale-index herd $e N=$n" --test substrate_shared_index -- --exact stale_index_is_updated_once_by_concurrent_readers
    SUBSTRATE_N=$n run "parallel reads $e N=$n" --test substrate_shared_index -- --exact concurrent_reads_overlap
  done
done
unset SUBSTRATE_ESTATE
for n in $ns; do
  SUBSTRATE_N=$n run "append race N=$n" -p nomograph-claim --test append_race -- --exact append_concurrent_processes_keep_every_line
done
run "staleness" -p nomograph-claim --test heads_staleness -- --exact same_line_count_edit_is_noticed

fs=$(df -T "$TMPDIR" | awk 'NR==2{print $2}')
report="$out/baseline-$stamp.json"
jq -s \
  --arg stamp "$stamp" \
  --arg host "$(uname -srm)" \
  --arg cpus "$(nproc 2>/dev/null || sysctl -n hw.ncpu)" \
  --arg fs "$fs" \
  --arg rev "$(git rev-parse --short HEAD 2>/dev/null || echo unknown)" \
  '{stamp: $stamp, host: $host, cpus: ($cpus|tonumber), tmp_fs: $fs, rev: $rev, results: .}' \
  "$raw" > "$report"

echo
echo "== substrate baseline $stamp ($(uname -sm), $(nproc) cpus, estates on $fs, rev $(git rev-parse --short HEAD 2>/dev/null || echo ?)) =="
echo
echo "-- estates"
jq -r '.results[] | select(.test=="estate") |
  "\(.estate): \(.logs) logs, \(.claims) claims, \(.log_bytes/1e6*10|round/10) MB logs, cold status \(.cold_status_ms) ms, index \(.index_bytes/1e6|round) MB"' "$report"
echo
echo "-- command storm (failures = database-already-open + other)"
{
  echo "estate N think_ms cmds failed db_open other rebuilds updates reuses p50_ms p95_ms max_ms wall_ms"
  jq -r '.results[] | select(.test=="storm") |
    "\(.estate) \(.n) \(.think_ms) \(.commands) \(.failed) \(.db_already_open) \(.other_failures) \(.rebuilds // "-") \(.updates // "-") \(.reuses // "-") \(.p50_ms) \(.p95_ms) \(.max_ms) \(.wall_ms)"' "$report"
} | column -t
echo
echo "-- storm latency by command kind (p50/p95/max ms)"
{
  echo "estate N think_ms kind p50_ms p95_ms max_ms"
  jq -r '.results[] | select(.test=="storm") | . as $r | .by_kind | to_entries[] |
    "\($r.estate) \($r.n) \($r.think_ms) \(.key|gsub(" ";"_")) \(.value.p50_ms) \(.value.p95_ms) \(.value.max_ms)"' "$report"
} | column -t
echo
echo "-- stale index hit by N readers at once (one update, no rebuild)"
{
  echo "estate N failed rebuilds updates reuses p50_ms max_ms wall_ms"
  jq -r '.results[] | select(.test=="herd") |
    "\(.estate) \(.n) \(.failed) \(.rebuilds) \(.updates // "-") \(.reuses) \(.p50_ms) \(.max_ms) \(.wall_ms)"' "$report"
} | column -t
echo
echo "-- warm reads: one process at a time vs N at once"
{
  echo "estate N reps solo_ms parallel_ms serialised_estimate_ms speedup p50_ms"
  jq -r '.results[] | select(.test=="parallel_reads") |
    "\(.estate) \(.n) \(.reps) \(.solo_ms) \(.parallel_ms) \(.serialised_estimate_ms) \(.speedup_vs_serial) \(.p50_ms)"' "$report"
} | column -t
echo
echo "-- read after write (median of reps)"
{
  echo "estate cold_ms warm_ms write_ms first_read_ms first_read_max_ms"
  jq -r '.results[] | select(.test=="read_after_write") |
    "\(.estate) \(.cold_ms) \(.warm_ms) \(.write_ms) \(.first_read_ms) \(.first_read_max_ms)"' "$report"
} | column -t
echo
echo "-- index size over write+read cycles"
{
  echo "estate cycles log_MB first_build_MB final_MB max_MB ratio"
  jq -r '.results[] | select(.test=="index_growth") |
    "\(.estate) \(.cycles) \(.log_bytes/1e6*10|round/10) \(.first_build_bytes/1e6*10|round/10) \(.final_bytes/1e6*10|round/10) \(.max_bytes/1e6*10|round/10) \(.growth_ratio*100|round/100)"' "$report"
} | column -t
echo
echo "-- long-lived reader holding the index"
jq -r '.results[] | select(.test=="long_reader") |
  "\(.estate): \(.failed)/\(.commands) commands failed (\(.db_already_open) database-already-open)"' "$report"
jq -r '.results[] | select(.test=="long_reader_mixed") |
  "\(.estate) with writer+readers: \(.failed)/\(.commands) failed, \(.rebuilds) rebuilds, \(.updates // "-") updates, holder saw \(.holder_claims) -> \(.holder_claims_after) claims, CLI after \(.claims_after)"' "$report"
echo
echo "-- append race (one shared log)"
{
  echo "N attempted append_ok append_errors present lost torn"
  jq -r '.results[] | select(.test=="append_race") |
    "\(.n) \(.attempted) \(.append_ok) \(.append_errors) \(.present_ids) \(.lost_lines) \(.torn_lines)"' "$report"
} | column -t
echo
echo "-- staleness"
jq -r '.results[] | select(.test=="staleness") |
  "same-line-count edit: heads changed=\(.heads_changed), index served \(.served|tojson) (expected \(.expected|tojson))"' "$report"
echo
echo "report: $report"
