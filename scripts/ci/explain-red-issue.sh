#!/usr/bin/env bash
# Keeps the one open issue that explain-red writes (#170), labeled main-red-explained.
#
#   GH_REPO=owner/name scripts/ci/explain-red-issue.sh report <run-id> <report.md> <job-result> [<run-url>]
#   GH_REPO=owner/name scripts/ci/explain-red-issue.sh close <run-id>
#
# report: the report becomes the issue's body, and a comment when its verdict is new. Nothing is
# posted when the run's workflow isn't red on main any more (a fix landed meanwhile), when a newer
# run of it on main has finished (its own report says what is red now), or when explain-red.sh
# refused the run. A verdict counts as said only in the body or in a comment by the workflow's bot
# (EXPLAIN_RED_BOT, default github-actions[bot]), so a marker pasted by anyone else changes nothing.
# close: closes the issue when no workflow is red on main.
#
# Which workflows are red is read from GitHub every time, never from the issue: for each workflow
# explain-red.yml watches, the conclusion of its latest finished push run on main (cancelled and
# skipped runs don't count). So jobs of different workflows running at once need no lock and can't
# lose a workflow; two that open an issue at the same moment keep the older and close the newer.
set -euo pipefail

GH=${GH:-gh}
here=$(cd "$(dirname "$0")" && pwd)
WORKFLOW_FILE=${EXPLAIN_RED_WORKFLOW:-$here/../../.github/workflows/explain-red.yml}
label=main-red-explained
bot=${EXPLAIN_RED_BOT:-github-actions[bot]}
title="Main is red: what broke it"

say() { echo "explain-red-issue: $*" >&2; }
usage() {
  sed -n 's/^#   //p' "$0" >&2
  exit 2
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# The workflows explain-red.yml lists under `workflows:`.
watched() { sed -n '/^ *workflows:$/,/^ *types:/s/^ *- \([A-Za-z0-9 _-]*[A-Za-z0-9]\).*$/\1/p' "$WORKFLOW_FILE"; }

# The watched workflows red on main now, comma-separated and sorted.
red_now() {
  local wf id c
  "$GH" api "repos/$GH_REPO/actions/workflows?per_page=100" >"$tmp/workflows"
  while read -r wf; do
    id=$(jq -r --arg n "$wf" '[.workflows[] | select(.name == $n) | .id] | first // empty' "$tmp/workflows")
    [[ -n "$id" ]] || continue
    c=$("$GH" api "repos/$GH_REPO/actions/workflows/$id/runs?branch=main&event=push&status=completed&per_page=20" \
      --jq '[.workflow_runs[] | .conclusion | select(. != "cancelled" and . != "skipped")] | first // "none"')
    case "$c" in
      success | neutral | none) ;;
      *) echo "$wf" ;;
    esac
  done < <(watched) | LC_ALL=C sort | paste -sd, -
}

# The open issues, oldest first.
open_issues() { "$GH" issue list --label "$label" --state open --json number --jq '.[].number' | sort -n; }

# Closes all but the oldest open issue; prints the oldest.
dedupe() {
  local nums keep n
  nums=$(open_issues)
  keep=$(head -n 1 <<<"$nums")
  tail -n +2 <<<"$nums" | while read -r n; do
    [[ -n "$n" ]] || continue
    "$GH" issue close "$n" --comment "Opened at the same time as #$keep, which goes on." >/dev/null
  done
  echo "$keep"
}

red_line() { echo "Red on main now: $1. The issue closes when they pass."; }

cmd_report() {
  local run=$1 file=$2 result=$3 url=${4:-} wf red zw verdict num mine prev at newest
  [[ "$run" =~ ^[0-9]+$ ]] || { say "bad run id: $run"; exit 1; }
  if [[ -f "$file" ]] && grep -q '^\*\*explain-red failed\*\*: refused' "$file"; then
    echo "explain-red refused run $run: no issue."
    return 0
  fi
  "$GH" api "repos/$GH_REPO/actions/runs/$run" >"$tmp/run"
  wf=$(jq -r .name "$tmp/run")
  at=$(jq -r .created_at "$tmp/run")
  red=$(red_now)
  if ! grep -qxF -- "$wf" <<<"${red//,/$'\n'}"; then
    echo "$wf is not red on main now (red: ${red:-none}): no issue."
    return 0
  fi
  # A newer failed push run of the same workflow on main: this report is stale (that run gets its
  # own). Only failures count, the runs that are explained: a newer run that ended another way
  # (timed out, startup failure) must not drop the only report while main is red.
  newest=$("$GH" api "repos/$GH_REPO/actions/workflows/$(jq -r .workflow_id "$tmp/run")/runs?branch=main&event=push&status=completed&per_page=20" \
    --jq '[.workflow_runs[] | select(.conclusion == "failure")] | first // {} | [(.id // "" | tostring), (.created_at // "")] | @tsv')
  if [[ "${newest%%$'\t'*}" != "$run" && "${newest#*$'\t'}" > "$at" ]]; then
    echo "A newer run of $wf on main finished (${newest%%$'\t'*}): run $run's report is stale, no issue."
    return 0
  fi
  # Plain text: at most 60 000 bytes, and no @mention reaches anyone.
  zw=$(printf '\342\200\213')
  {
    if [[ -s "$file" ]]; then head -c 60000 "$file"; else echo "**explain-red failed**: it wrote no report."; fi
    if [[ "$result" != success ]]; then printf '\nThe explain-red job ended %s%s.\n' "$result" "${url:+: $url}"; fi
  } | sed "s/@/@$zw/g" >"$tmp/report"
  { cat "$tmp/report"; echo; red_line "$red"; } >"$tmp/body"
  verdict=$(grep -o '<!-- explain-red verdict: .* -->' "$tmp/report" | tail -n 1 || true)

  num=$(open_issues | head -n 1)
  if [[ -z "$num" ]]; then
    "$GH" label create "$label" --color B60205 --description "explain-red: why main is red" >/dev/null 2>&1 || true
    mine=$("$GH" issue create --title "$title" --label "$label" --body-file "$tmp/body")
    mine=${mine##*/}
    num=$(dedupe)
    [[ "$num" != "$mine" ]] || { echo "Opened #$num."; return 0; }
  fi
  prev=$("$GH" issue view "$num" --json body --jq .body)
  "$GH" issue edit "$num" --body-file "$tmp/body" >/dev/null
  # One comment per verdict: a later red push that fails the same way only updates the body. Only
  # the bot's comments count.
  { echo "$prev"; "$GH" api "repos/$GH_REPO/issues/$num/comments?per_page=100" --paginate \
    --jq ".[] | select(.user.login == \"$bot\") | .body"; } >"$tmp/said"
  if [[ -n "$verdict" ]] && grep -qF -- "$verdict" "$tmp/said"; then
    echo "Updated #$num; its verdict is already there."
  else
    "$GH" issue comment "$num" --body-file "$tmp/report" >/dev/null
    echo "Updated #$num and commented."
  fi
}

cmd_close() {
  local run=$1 wf url red nums n prev
  [[ "$run" =~ ^[0-9]+$ ]] || { say "bad run id: $run"; exit 1; }
  nums=$(open_issues)
  [[ -n "$nums" ]] || { echo "No open issue."; return 0; }
  "$GH" api "repos/$GH_REPO/actions/runs/$run" >"$tmp/run"
  wf=$(jq -r .name "$tmp/run")
  url=$(jq -r .html_url "$tmp/run")
  red=$(red_now)
  if [[ -z "$red" ]]; then
    while read -r n; do
      "$GH" issue close "$n" --comment "$wf passed on main ($url): main is green." >/dev/null
      echo "Closed #$n."
    done <<<"$nums"
    return 0
  fi
  n=$(head -n 1 <<<"$nums")
  prev=$("$GH" issue view "$n" --json body --jq .body)
  if grep -qxF -- "$(red_line "$red")" <<<"$prev"; then
    echo "#$n already says: $red."
    return 0
  fi
  { grep -v '^Red on main now: ' <<<"$prev" || true; red_line "$red"; } >"$tmp/body"
  "$GH" issue edit "$n" --body-file "$tmp/body" >/dev/null
  "$GH" issue comment "$n" --body "$wf passed on main ($url). Still red: $red." >/dev/null
  echo "Updated #$n: still red: $red."
}

[[ -n "${GH_REPO:-}" ]] || { say "GH_REPO is not set"; usage; }
case "${1:-}" in
  report) (($# == 4 || $# == 5)) || usage; cmd_report "${@:2}" ;;
  close) (($# == 2)) || usage; cmd_close "$2" ;;
  *) usage ;;
esac
