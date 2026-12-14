#!/usr/bin/env bash
# Fetches a window of this repository's workflow runs, the jobs (with steps) of every CI, Web,
# Miri and Release run, and the logs of the Rust jobs, into DIR for stages.py, wall.py and
# logsplit.py.
#
#   tools/ci-spikes/scripts/fetch-ci.sh DIR 2026-12-05
set -euo pipefail
dir=${1:?output dir}; since=${2:?YYYY-MM-DD}; repo=${REPO:-tinkworks/rust-build}
mkdir -p "$dir/jobs" "$dir/logs"
for p in 1 2 3 4 5 6 7 8 9 10; do
  gh api "repos/$repo/actions/runs?per_page=100&page=$p&created=>=$since" >"$dir/runs_$p.json"
  [[ $(jq '.workflow_runs|length' "$dir/runs_$p.json") -lt 100 ]] && break
done
jq -s '[.[].workflow_runs[]]' "$dir"/runs_*.json >"$dir/runs.json"
jq -r '.[] | select(.name|test("^(CI|Web|Miri|Release)$")) | .id' "$dir/runs.json" |
  xargs -P 8 -I{} sh -c "gh api 'repos/$repo/actions/runs/{}/jobs?per_page=100&filter=all' > '$dir/jobs/{}.json'"
python3 -I "$(dirname "$0")/stages.py" "$dir" >/dev/null
python3 -I -c "
import json
for x in json.load(open('$dir/rows.json')):
    if x['wf']=='CI' and x['job'] in ('test','build','lint','coverage') and x['concl']=='success': print(x['jobid'],x['job'],x['event'])
" >"$dir/joblist.txt"
cut -d' ' -f1 "$dir/joblist.txt" | xargs -P 8 -I{} sh -c "gh api 'repos/$repo/actions/jobs/{}/logs' > '$dir/logs/{}.txt' || rm -f '$dir/logs/{}.txt'"
