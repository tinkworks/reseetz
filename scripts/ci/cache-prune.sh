#!/usr/bin/env bash
# Deletes superseded Actions cache entries (scripts/ci/cache-budget.sh --stale: older copies in a
# key group, per ref; the newest stays). ci.yml runs it after a main push saved its entries, so the
# per-commit workspace entries (scripts/ci/workspace-cache.sh) don't pile up until the daily Audit.
#
#   GH_TOKEN=… REPO=owner/name scripts/ci/cache-prune.sh
#
# An API error while listing fails before anything is deleted: a short list could make the newest
# copy of a group look superseded.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
: "${REPO:?REPO=owner/name}"

all=
page=1
while :; do
  rows=$(gh api "repos/$REPO/actions/caches?per_page=100&page=$page" \
    --jq '.actions_caches[] | [.id, .key, .size_in_bytes, .ref, .last_accessed_at] | @tsv')
  [[ -n "$rows" ]] || break
  all+="$rows"$'\n'
  page=$((page + 1))
done

n=0
for id in $("$here/cache-budget.sh" --stale <<<"$all"); do
  gh api -X DELETE "repos/$REPO/actions/caches/$id" --silent
  echo "deleted superseded cache $id"
  n=$((n + 1))
done
echo "cache-prune: $n superseded entries deleted"
