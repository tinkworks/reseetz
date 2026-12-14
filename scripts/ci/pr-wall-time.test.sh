#!/usr/bin/env bash
# Tests for pr-wall-time.py on saved Actions answers, no network: wall time to `ci`, the last and
# longest job, queue and run time, skipped jobs, a run held behind another, and a run without `ci`.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script="$here/pr-wall-time.py"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fails=0

# expect <description> <json file> <python expression over the report `r`, true when right>
expect() {
  if python3 -I -c 'import json,sys; r=json.load(open(sys.argv[1])); sys.exit(0 if eval(sys.argv[2]) else 1)' "$2" "$3"; then
    echo "ok   $1"
  else
    echo "FAIL $1: $3"
    fails=$((fails + 1))
  fi
}

# Run 7 was created at 09:55:00, held behind a canceled run, and its first job at 10:00:00. `big`
# is the longest job (5 min) but `late` ends last. `slow` is skipped with started == completed,
# `skip` by conclusion; neither counts. `ci` ends at 10:06:30.
mkdir -p "$work/one"
cat >"$work/one/runs.json" <<'J'
{"total_count":1,"workflow_runs":[{"id":7,"created_at":"2026-12-01T09:55:00Z"}]}
J
cat >"$work/one/jobs-7.json" <<'J'
{"total_count":6,"jobs":[
 {"name":"big","conclusion":"success","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:00:30Z","completed_at":"2026-12-01T10:05:30Z"},
 {"name":"late","conclusion":"success","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:03:00Z","completed_at":"2026-12-01T10:06:00Z"},
 {"name":"slow","conclusion":"success","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:09:00Z","completed_at":"2026-12-01T10:09:00Z"},
 {"name":"skip","conclusion":"skipped","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:08:00Z","completed_at":"2026-12-01T10:08:59Z"},
 {"name":"ci","conclusion":"success","created_at":"2026-12-01T10:06:00Z","started_at":"2026-12-01T10:06:10Z","completed_at":"2026-12-01T10:06:30Z"}]}
J
python3 -I "$script" --from "$work/one" --json >"$work/one.json"
expect "wall time runs from the first job to ci" "$work/one.json" "r['runs'][0]['wall']==390"
expect "since run counts from the run's own created_at" "$work/one.json" \
  "r['runs'][0]['since_run']==690 and r['runs'][0]['held']==300"
expect "the last job is not the longest" "$work/one.json" \
  "r['runs'][0]['last_job']=='late' and r['runs'][0]['longest_job']=='big'"
expect "skipped jobs and ci are not in the job list" "$work/one.json" \
  "sorted(j['name'] for j in r['runs'][0]['jobs'])==['big','late']"
expect "queue and run time of a job" "$work/one.json" \
  "[(j['queue'],j['run']) for j in r['runs'][0]['jobs'] if j['name']=='big']==[(30,300)]"

# Four runs of `a` with run times 10, 20, 30, 40 s (queue 1 s): the median is 25 s, the p90 the
# slowest, which was observed.
mkdir -p "$work/four"
echo '[{"id":1},{"id":2},{"id":3},{"id":4}]' >"$work/four/runs.json"
for i in 1 2 3 4; do
  end=$((i * 10))
  printf '[{"name":"a","conclusion":"success","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:00:01Z","completed_at":"2026-12-01T10:%02d:%02dZ"},{"name":"ci","conclusion":"success","created_at":"2026-12-01T10:00:10Z","started_at":"2026-12-01T10:00:11Z","completed_at":"2026-12-01T10:%02d:%02dZ"}]\n' \
    0 $((end + 1)) 0 $((end + 2)) >"$work/four/jobs-$i.json"
done
python3 -I "$script" --from "$work/four" --json >"$work/four.json"
expect "median and p90 of four runs" "$work/four.json" \
  "r['summary']['jobs']['a']['run']=={'median':25,'p90':40} and r['summary']['wall']['p90']==42"
expect "runs.json without created_at has no since-run time" "$work/four.json" \
  "r['runs'][0]['since_run'] is None and r['summary']['since_run'] is None"

out=$(python3 -I "$script" --from "$work/one")
if [[ $out == *"6m30s"* && $out == *"11m30s"* && $out == *"late"* && $out == *"big"* ]]; then
  echo "ok   the table"
else
  echo "FAIL the table: $out"
  fails=$((fails + 1))
fi

# A run with no finished ci is left out; with none left the script fails.
mkdir -p "$work/none"
echo '[{"id":8}]' >"$work/none/runs.json"
echo '[{"name":"a","conclusion":"success","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:00:01Z","completed_at":"2026-12-01T10:00:11Z"}]' >"$work/none/jobs-8.json"
if python3 -I "$script" --from "$work/none" >/dev/null 2>&1; then
  echo "FAIL a run without ci is an error"
  fails=$((fails + 1))
else
  echo "ok   a run without ci is an error"
fi

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
