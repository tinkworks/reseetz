#!/usr/bin/env bash
# The Actions cache against its budget (docs/ci.md "Caches"). GitHub keeps 10 GB per repository
# and evicts the least recently used entry past that, so an over-full cache silently drops the
# entries CI needs most. Reads one cache per line on stdin, as
#
#   gh api "repos/$repo/actions/caches?per_page=100&page=N" \
#     --jq '.actions_caches[] | [.id, .key, .size_in_bytes, .ref, .last_accessed_at] | @tsv'
#
#   scripts/ci/cache-budget.sh [budget-bytes]     report; exit 1 above the budget (default 8 GB)
#   scripts/ci/cache-budget.sh --stale            print the ids of superseded entries
#
# Entries are grouped by key without its last segment (rust-cache keys end in an environment hash,
# kept, and a lockfile hash, dropped; fuzz corpus keys end in a run id), per ref. ci-setup's `deps-` keys end
# in two, the lockfile's and the manifests', and `-again` marks the entry that replaces a refused one.
# A group with more than one entry holds stale copies: the newest stays, the rest are superseded. Report goes to stdout and, in Actions, to the
# step summary; a superseded entry is a warning, an over-budget total an error.
set -euo pipefail

mode=report budget=$((8 * 1024 * 1024 * 1024))
case "${1:-}" in
  --stale) mode=stale ;;
  "") ;;
  *[!0-9]*) echo "usage: cache-budget.sh [budget-bytes] | --stale" >&2; exit 2 ;;
  *) budget=$1 ;;
esac

# id key size ref accessed -> group ref accessed id size, newest first within a group.
rows=$(awk -F'\t' 'NF >= 5 {
  g = $2
  sub(/-again$/, "", g)
  if (match(g, /-[0-9a-f]+$/) && RLENGTH > 8) g = substr(g, 1, RSTART - 1)
  # A git id is the lockfile. What is in front of it is the hash of the toolchain, and stays.
  if (g ~ /^deps-/ && match(g, /-[0-9a-f]+$/) && RLENGTH == 41) g = substr(g, 1, RSTART - 1)
  print g "\t" $4 "\t" $5 "\t" $1 "\t" $3
}' | sort -t$'\t' -k1,1 -k2,2 -k3,3r)

if [[ "$mode" == stale ]]; then
  awk -F'\t' '{ k = $1 "\t" $2; if (k == prev) print $4; prev = k }' <<<"$rows"
  exit 0
fi

report=$(awk -F'\t' -v budget="$budget" '
  function gb(b) { return sprintf("%.2f GB", b / 1073741824) }
  NF >= 5 {
    total += $5; k = $1 " (" $2 ")"; size[k] += $5; n[k]++
  }
  END {
    printf "Actions cache: %s of %s budget\n\n| Group (ref) | Entries | Size |\n| --- | --- | --- |\n", gb(total), gb(budget); fflush()
    for (k in size) printf "| %s | %d | %s |\n", k, n[k], gb(size[k]) | "sort -t\"|\" -k4,4gr"
    close("sort -t\"|\" -k4,4gr")
    for (k in n) if (n[k] > 1) printf "::warning::%s holds %d entries; the older ones are stale (cache-budget.sh --stale)\n", k, n[k]
    if (total > budget) printf "::error::the Actions cache holds %s, over its %s budget: GitHub evicts past 10 GB\n", gb(total), gb(budget)
  }' <<<"$rows")
echo "$report"
[[ -z "${GITHUB_STEP_SUMMARY:-}" ]] || grep -v '^::' <<<"$report" >>"$GITHUB_STEP_SUMMARY"
! grep -q '^::error::' <<<"$report"
