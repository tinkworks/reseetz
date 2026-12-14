#!/usr/bin/env bash
# Run one part of main's CI at one commit, so a worker can reproduce and forward-fix a red main
# without pushing. Sends a repository_dispatch event (needs only Contents write, which cloud agent
# sessions have; workflow_dispatch needs Actions write). The same inputs are on each workflow's
# "Run workflow" button.
#
#   scripts/ci/dispatch.sh <workflow> <jobs> [ref]
#
#   workflow  the event type the workflow listens for, then its job ids:
#               ci      static,lint,cross,features,test,integration,coverage,build
#               web     web,e2e
#               miri    miri
#               reads   reads
#               hosts   macos,windows
#               strip   strip
#               template template
#   jobs      comma-separated job ids without spaces, or "all"
#   ref       branch, tag or commit; default: main. A local commit is expanded to its full SHA.
#
# Repository: $GH_REPO, else the `origin` remote.
set -euo pipefail

usage() { sed -n '/^#   scripts/,/^# Repository/p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2; }
[[ $# -ge 2 && $# -le 3 ]] || usage
workflow=$1 jobs=$2 ref=${3:-main}

case "$workflow" in
  ci | hosts | reads | strip | template) ;;
  web) ;; # strip:web
  miri) ;; # strip:boundary-example
  *) echo "unknown workflow: $workflow" >&2; usage ;;
esac
[[ "$jobs" =~ ^[a-z0-9_-]+(,[a-z0-9_-]+)*$ ]] || { echo "jobs: comma-separated ids, no spaces" >&2; exit 2; }

if full=$(git rev-parse --verify --quiet "$ref^{commit}" 2>/dev/null) && [[ "$ref" =~ ^[0-9a-f]{7,39}$ ]]; then
  ref=$full
fi

repo=${GH_REPO:-$(git remote get-url origin | sed -E 's#^(https://|git@)[^/:]+[/:]##; s#\.git$##')}

gh api -X POST "repos/$repo/dispatches" \
  -f event_type="$workflow" \
  -f "client_payload[jobs]=$jobs" \
  -f "client_payload[ref]=$ref" >/dev/null
echo "dispatched $workflow jobs=$jobs ref=$ref on $repo"
echo "runs: https://github.com/$repo/actions?query=event%3Arepository_dispatch"
