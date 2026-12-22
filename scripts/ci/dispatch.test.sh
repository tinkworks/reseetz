#!/usr/bin/env bash
# A dispatched run never posts the required `ci` check, and runs only the jobs it was asked for
# (tinkworks/rust-build#250). Offline: reads the workflow files, no GitHub.
#
# - No workflow that a dispatch starts has a job whose check is named `ci`. ci.yml takes no dispatch
#   itself; ci-dispatch.yml calls it, so its checks are `<caller job> / <job>`.
# - ci-dispatch.yml passes ci.yml the inputs it declares, grants every permission ci.yml's jobs ask
#   for (GitHub refuses the run before it starts otherwise), and takes dispatch.sh's `ci` event.
# - Every event type dispatch.sh sends has a workflow that listens for it.
# - A dispatch of `test` alone runs only `test` (from the jobs' `if:`).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
wf=$root/.github/workflows
REQUIRED=ci
fail=0
bad() {
  echo "FAIL: $*" >&2
  fail=1
}

# The triggers of a workflow: the keys of its top-level `on:` block.
triggers() { awk '/^on:/ { on = 1; next } on && /^[^ #]/ { exit } on && /^  [a-z_]+:/ { sub(/^  /, ""); sub(/:.*/, ""); print }' "$1"; }
# Its jobs, one line each: id, name (or the id), uses (or -), tab-separated.
jobs_of() {
  awk '
    function out() { if (id != "") printf "%s\t%s\t%s\n", id, (name == "" ? id : name), (uses == "" ? "-" : uses) }
    /^jobs:/ { in_jobs = 1; next }
    in_jobs && /^[^ #]/ { exit }
    in_jobs && /^  [A-Za-z0-9_-]+:[ ]*(#.*)?$/ { out(); id = $1; sub(/:$/, "", id); name = ""; uses = ""; next }
    in_jobs && /^    name: / { name = $0; sub(/^    name: */, "", name); gsub(/^["\x27]|["\x27]$/, "", name) }
    in_jobs && /^    uses: / { uses = $0; sub(/^    uses: */, "", uses); sub(/ *#.*/, "", uses) }
    END { out() }' "$1"
}
# The check names a workflow's jobs post: a job that calls a local workflow posts `<name> / <job>`.
checks_of() {
  local id name uses called cname
  while IFS=$'\t' read -r id name uses; do
    case "$uses" in
      ./.github/workflows/*)
        called=$root/${uses#./}
        [[ -f "$called" ]] || { bad "$1: job $id calls $uses, which doesn't exist"; continue; }
        while IFS=$'\t' read -r _ cname _; do echo "$name / $cname"; done < <(jobs_of "$called")
        ;;
      *) echo "$name" ;;
    esac
  done < <(jobs_of "$1")
}

# 1. No dispatched run posts `ci`.
dispatched=()
for f in "$wf"/*.yml; do
  t=$(triggers "$f")
  grep -qxE 'workflow_dispatch|repository_dispatch' <<<"$t" || continue
  dispatched+=("${f##*/}")
  if grep -qxF "$REQUIRED" < <(checks_of "$f"); then
    bad "${f##*/} takes a dispatch and posts a check named exactly \`$REQUIRED\`, the required check: a subset run could turn a red PR green"
  fi
done
[[ " ${dispatched[*]} " == *" ci-dispatch.yml "* ]] || bad "ci-dispatch.yml takes no dispatch"
[[ " ${dispatched[*]} " != *" ci.yml "* ]] || bad "ci.yml takes a dispatch itself: dispatch it through ci-dispatch.yml"
grep -qxF "$REQUIRED" < <(checks_of "$wf/ci.yml") || bad "ci.yml has no job \`$REQUIRED\` any more: update REQUIRED and the ruleset"
grep -qxF "dispatch / $REQUIRED" < <(checks_of "$wf/ci-dispatch.yml") || bad "ci-dispatch.yml's verdict isn't \`dispatch / $REQUIRED\`"

# 2. ci-dispatch.yml calls ci.yml with what it declares and grants what it asks for.
grep -qxF workflow_call < <(triggers "$wf/ci.yml") || bad "ci.yml isn't callable (workflow_call)"
[[ "$(jobs_of "$wf/ci-dispatch.yml" | cut -f3 | sort -u)" == ./.github/workflows/ci.yml ]] ||
  bad "ci-dispatch.yml has a job that doesn't call ci.yml: its check could be named anything"
grep -qE '^    types: \[ci\]' "$wf/ci-dispatch.yml" || bad "ci-dispatch.yml doesn't take dispatch.sh's \`ci\` event"
for input in jobs ref; do
  grep -qE "^      $input:" < <(awk '/^  workflow_call:/ { c = 1; next } c && /^  [a-z]/ { exit } c' "$wf/ci.yml") ||
    bad "ci.yml's workflow_call has no input $input"
  grep -qE "^      $input: " "$wf/ci-dispatch.yml" || bad "ci-dispatch.yml doesn't pass $input"
done
# Every `scope: level` under a `permissions:` key, deepest level per scope.
perms() {
  awk '
    /^ *permissions:/ { match($0, /^ */); ind = RLENGTH; p = 1; next }
    p { match($0, /^ */); if (RLENGTH <= ind || $0 !~ /^ *[a-z-]+: *(read|write|none)/) { p = 0; next }
        s = $1; sub(/:$/, "", s); print s, $2 }' "$1" |
    awk '{ r = ($2 == "write" ? 2 : $2 == "read" ? 1 : 0); if (r > m[$1]) m[$1] = r; if (!($1 in m)) m[$1] = r }
         END { for (s in m) print s, m[s] }' | sort
}
granted=$(perms "$wf/ci-dispatch.yml")
while read -r scope want; do
  got=$(awk -v s="$scope" '$1 == s { print $2 }' <<<"$granted")
  ((${got:-0} >= want)) || bad "ci.yml asks for $scope at level $want, ci-dispatch.yml grants ${got:-0}: the dispatch would not start"
done < <(perms "$wf/ci.yml")

# 3. Every event type dispatch.sh sends has its workflow.
types=$(sed -n '/^case "\$workflow" in/,/^esac/p' "$here/dispatch.sh" | sed -nE 's/^  ([a-z][a-z |-]*)\) ;;.*/\1/p' | tr '|' '\n' | tr -d ' ')
[[ -n "$types" ]] || bad "found no event type in dispatch.sh"
for t in $types; do
  grep -lE "^    types: \[$t\]" "$wf"/*.yml >/dev/null || bad "dispatch.sh sends \`$t\`, which no workflow takes"
done
[[ "$(grep -lE '^    types: \[ci\]' "$wf"/*.yml)" == "$wf/ci-dispatch.yml" ]] || bad "the \`ci\` event goes elsewhere than ci-dispatch.yml"

# 4. A subset runs only what was asked for. Whether each job `ci` needs runs on a dispatch of $jobs, from its `if:`; a
# shape this doesn't know fails, so a new job can't run on every dispatch unnoticed.
sel() { echo "contains(format(',{0},', inputs.jobs || github.event.client_payload.jobs || 'all'), ',$1,') || (inputs.jobs || github.event.client_payload.jobs || 'all') == 'all'"; }
if_of() { awk -v j="  $1:" '$0 == j { in_job = 1; next } in_job && /^  [^ ]/ { exit } in_job && /^    if: / { sub(/^    if: /, ""); print; exit }' "$wf/ci.yml"; }
needs=$(awk '/^  ci:/ { c = 1; next } c && /^  [^ ]/ { exit } c && /^    needs: / { sub(/^    needs: \[/, ""); sub(/\].*/, ""); gsub(/,/, " "); print }' "$wf/ci.yml")
[[ -n "$needs" ]] || bad "found no needs: on ci.yml's ci job"
needs_json() { # <jobs asked for>
  local asked=$1 j cond picked run json="{"
  for j in $needs; do
    cond=$(if_of "$j")
    picked=false
    [[ "$asked" == all || ",$asked," == *",$j,"* ]] && picked=true
    if [[ "$cond" == "$(sel "$j")" ]]; then
      run=$picked
    elif [[ "$cond" == "github.event_name != 'pull_request' && ($(sel "$j"))" ]]; then
      run=$picked
    elif [[ "$cond" == "github.event_name == 'pull_request'"* ]]; then
      run=false
    else
      bad "can't tell whether $j runs on a dispatch from its if: ${cond:-(none)}"
      run=true
    fi
    [[ "$run" == true ]] && json+="\"$j\":{\"result\":\"success\"}," || json+="\"$j\":{\"result\":\"skipped\"},"
  done
  echo "${json%,}}"
}
json=$(needs_json test)
ran=$(jq -r 'to_entries[] | select(.value.result != "skipped") | .key' <<<"$json" | paste -sd, -)
[[ "$ran" == test ]] || bad "a dispatch of test runs [$ran]"
for j in static lint cross features coverage build; do
  [[ " $needs " == *" $j "* ]] || bad "ci doesn't need $j any more: update this test and dispatch.sh's list"
done
all=$(needs_json all | jq -r 'to_entries[] | select(.value.result != "skipped") | .key' | paste -sd, -)
[[ "$all" == static,lint,cross,features,test,coverage,build ]] || bad "a dispatch of all runs [$all]"

[[ $fail == 0 ]] && echo "dispatch: ok"
exit $fail
