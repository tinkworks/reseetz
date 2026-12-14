#!/usr/bin/env bash
# Pick a job's runner: the repository's self-hosted pool when it opts in, else the hosted label.
#
#   runner.sh <id> <hosted-label>     writes <id>=<runs-on as JSON> to $GITHUB_OUTPUT (or stdout)
#
# Env: POOL       the pool's labels as a JSON array, from a repository variable
#                 (vars.MACOS_RUNNER_POOL = ["self-hosted","macOS","ARM64"]); empty: hosted.
#      REPO       github.repository.
#      HEAD_REPO  the pull request head's repository; empty for other events.
#      HOME_REPO  the repository the pool serves; default: .github/home-repository.
#
# The pool is used only when POOL is set, REPO is the home repository, and the code is the
# repository's own. The variable alone isn't enough: a fork or a transferred copy keeps the
# workflow, and its jobs would wait for runners that aren't there. A pull request from a fork
# stays on hosted runners: its code doesn't run on the pool's machines. When POOL is set and REPO
# isn't home (a transfer, a rename, a fork), the run says so with a warning that names both,
# so the fallback shows on the run instead of only on the bill.
set -euo pipefail
id=$1 hosted=$2
home=${HOME_REPO:-$(tr -d '[:space:]' <"$(dirname "$0")/../../.github/home-repository")}
out=${GITHUB_OUTPUT:-/dev/stdout}
pick() { printf '%s=%s\n' "$id" "$1" >>"$out"; }
hosted_json=$(jq -cn --arg l "$hosted" '$l')

if [[ -z "${POOL:-}" ]]; then
  pick "$hosted_json"
  exit 0
fi
pool=$(jq -ce 'select(type == "array" and length > 0 and all(.[]; type == "string"))' <<<"$POOL" 2>/dev/null) || {
  echo "::error title=Runner pool::$id: the pool variable must be a JSON array of runner labels, e.g. [\"self-hosted\",\"macOS\"]; got: $POOL"
  exit 1
}
if [[ "${REPO:-}" != "$home" ]]; then
  echo "::warning title=Runner pool skipped::$id runs on $hosted: the pool serves $home and this is ${REPO:-unknown}. After a transfer or rename, update .github/home-repository (docs/template.md, \"Transferring the repository\")."
  pick "$hosted_json"
elif [[ -n "${HEAD_REPO:-}" && "$HEAD_REPO" != "$REPO" ]]; then
  echo "::notice title=Runner pool skipped::$id runs on $hosted: a pull request from $HEAD_REPO doesn't run on self-hosted runners."
  pick "$hosted_json"
else
  echo "::notice title=Runner pool::$id runs on the pool $pool"
  pick "$pool"
fi
