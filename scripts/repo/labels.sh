#!/usr/bin/env bash
# Create or update the labels in .github/labels.tsv on a repository, so a project made from the
# template gets the triage labels (docs/triage.md) and the ones its workflows read. Never deletes
# or renames a label. Safe to rerun: a label that already matches is left alone.
#
#   scripts/repo/labels.sh [--dry-run] [owner/repo]
#
# Needs gh with write access to the repository's issues.
set -euo pipefail

dry=false
if [[ "${1:-}" == --dry-run ]]; then dry=true; shift; fi
repo=${1:-${GITHUB_REPOSITORY:-$(gh repo view --json nameWithOwner --jq .nameWithOwner)}}
file="$(dirname "$0")/../../.github/labels.tsv"

have="" page=1
while :; do
  # An API error stops here: an empty list would make every label look missing.
  rows=$(gh api "repos/$repo/labels?per_page=100&page=$page" \
    --jq '.[] | [.name, .color, (.description // "")] | @tsv')
  [[ -n "$rows" ]] || break
  have+="$rows"$'\n'
  page=$((page + 1))
done

while IFS=$'\t' read -r name color desc; do
  [[ -z "$name" || "$name" == \#* ]] && continue
  [[ "$name" =~ ^[a-z0-9:-]+$ && "$color" =~ ^[0-9a-f]{6}$ ]] || { echo "labels.tsv: bad line: $name" >&2; exit 2; }
  # GitHub label names are case-insensitive: `Bug` is the label `bug`.
  current=$(awk -F'\t' -v n="$name" 'tolower($1) == n' <<<"$have")
  if [[ -z "$current" ]]; then
    echo "create $name"
    $dry || gh api -X POST "repos/$repo/labels" --silent -f name="$name" -f color="$color" -f description="$desc"
  elif [[ "$current" != "$name"$'\t'"$color"$'\t'"$desc" ]]; then
    echo "update $name"
    old=${current%%$'\t'*}
    old=${old// /%20}
    $dry || gh api -X PATCH "repos/$repo/labels/${old//:/%3A}" --silent -f new_name="$name" -f color="$color" -f description="$desc"
  else
    echo "ok $name"
  fi
done <"$file"
