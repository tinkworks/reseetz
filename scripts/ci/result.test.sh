#!/usr/bin/env bash
# Table test for result.sh: want (green|red), event, then the jobs' results. No network: only a push
# asks GitHub for the previous run.
set -euo pipefail
here=$(dirname "$0")
fail=0
check() {
  local want=$1 event=$2 needs=$3 got=red
  if STALE_BASE=off NEEDS=$needs EVENT=$event WORKFLOW=ci.yml REPO=o/r SHA=0123456789ab RUN_ID=1 GITHUB_STEP_SUMMARY=/dev/null \
    "$here/result.sh" >/dev/null; then got=green; fi
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: $event $needs -> $got, want $want" >&2
    fail=1
  fi
}
check green pull_request '{"fmt":{"result":"success"},"build":{"result":"skipped"}}'
check red pull_request '{"fmt":{"result":"failure"},"test":{"result":"success"}}'
check red pull_request '{"fmt":{"result":"cancelled"}}'
check green repository_dispatch '{"fmt":{"result":"skipped"},"test":{"result":"success"}}'
check red repository_dispatch '{"fmt":{"result":"skipped"},"test":{"result":"skipped"}}'
check red workflow_dispatch '{"fmt":{"result":"skipped"}}'
[[ $fail == 0 ]] && echo "result.sh: ok"
exit $fail
