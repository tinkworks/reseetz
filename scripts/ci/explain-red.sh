#!/usr/bin/env bash
# Explains a red run on main (#170): which merge broke it, or that nothing in the repository did,
# and why the pull request was green. Writes a Markdown report to stdout, progress to stderr.
#
#   REPO=owner/name scripts/ci/explain-red.sh <run-id>
#   scripts/ci/explain-red.sh command <job> <step> <log>   the check it would run for a failed job
#   scripts/ci/explain-red.sh replay <workflow.yml> <job>  its environment, or why it can't rerun it
#
# Run from a clone with main's history (fetch-depth 0). It explains only a run of a push to main of
# this repository, at a commit on origin/main: it runs that commit's code, so never anyone else's.
# It reruns only the jobs in REPLAYABLE below, with the environment their workflow file gives them
# at the red commit; any other job (a service, features, a matrix, another host) is inferred.
# The steps:
#   1. Run the failed check on the last commit the same workflow passed on main. If it fails there
#      too (for tests: the same tests fail), stop: something outside the repository changed (an
#      advisory, a runner, a service). If it can't run there (exit 126/127, a package cargo doesn't
#      find, tests that fail before any test runs: the check came in the range), it counts as passing.
#   2. Run it on the red commit. If it passes, stop: the failure doesn't reproduce (a flaky test).
#      Otherwise bisect the merges between, on one work tree and one build folder.
#   3. Say why the first failing merge's pull request was green: its checks never ran the workflow,
#      skipped the job, or passed on an older main (naming the merges it didn't see, those that
#      touch a file the failure names or the merge changed first).
# A job it can't rerun faithfully: steps 1 and 2 are then inferred from the history (the one merge in
# the range, or the one that added the failed test), and the report says so.
#
# Environment: GH (default gh); EXPLAIN_RED_DIR, the work tree to check commits out in (kept, so a
# second run reuses its build; default a temporary one); EXPLAIN_RED_CHECK, a command to run instead
# of the derived one (for a job it reruns); EXPLAIN_RED_HOST (linux, macos, windows; default this machine's).
# GH_TOKEN goes to `gh` only: the checks run without it.
#
# On a failure it still ends the report, with "explain-red failed: <why>", and exits non-zero. A
# finished report ends in a marker naming its verdict, so the issue gets one comment per verdict.
set -Eeuo pipefail

GH=${GH:-gh}
gh_token=${GH_TOKEN:-}
unset GH_TOKEN GITHUB_TOKEN

say() { echo "explain-red: $*" >&2; }
# Strips color escapes (BSD sed has no \x1b).
plain() { sed -E "s/$(printf '\033')\[[0-9;]*m//g" "$1"; }

# The host a job runs on, from its name and runner labels.
host_of() {
  case "$(tr '[:upper:]' '[:lower:]' <<<"$*")" in
    *windows*) echo windows ;;
    *macos* | *mac-* | *darwin*) echo macos ;;
    *) echo linux ;;
  esac
}

this_host() {
  if [[ -n "${EXPLAIN_RED_HOST:-}" ]]; then echo "$EXPLAIN_RED_HOST"; return; fi
  case "$(uname -s)" in
    Darwin) echo macos ;;
    MINGW* | MSYS* | CYGWIN*) echo windows ;;
    *) echo linux ;;
  esac
}

# Failed nextest tests in a job log, one "<binary-id> <test>" per line.
failed_tests() {
  plain "$1" |
    sed -nE 's/.*FAIL \[ *[0-9.]+s\] (\([^)]*\) )?([A-Za-z0-9_:/.-]+) ([A-Za-z0-9_:]+)[[:space:]]*$/\2 \3/p' |
    LC_ALL=C sort -u
}

# The check that reproduces a failed job: a nextest run of just its failed tests, a check of the
# static job (scripts/ci/together.sh prints `== <name>: failed`), or the failed step's own command
# when it is a plain cargo or script call. Empty when none is known.
command_for() {
  local job=$1 step=$2 log=$3 tests pkgs="" expr="" bin t name cmds=()
  tests=$(failed_tests "$log")
  if [[ -n "$tests" ]]; then
    while read -r bin t; do
      [[ " $pkgs " == *" -p ${bin%%::*} "* ]] || pkgs+=" -p ${bin%%::*}"
      expr+="${expr:+ | }(binary_id($bin) & test(=$t))"
    done <<<"$tests"
    echo "cargo nextest run --locked --cargo-profile ci --profile ci --no-tests=pass${pkgs} -E '$expr'"
    return
  fi
  while read -r name; do
    case "$name" in
      fmt) cmds+=('cargo fmt --all --check') ;;
      deny) cmds+=('cargo deny --locked check') ;;
      shear) cmds+=('cargo shear') ;;
      unsafe) cmds+=('scripts/check-unsafe.sh') ;;
      repo-rules | lock-rules) cmds+=("scripts/ci/$name.sh") ;;
      actionlint | shellcheck | typos | zizmor | links | scripts) cmds+=("scripts/lint.sh --require $name") ;;
    esac
  done < <(plain "$log" | sed -nE 's/^([^ ]+ )?== ([a-z-]+): failed.*/\2/p' | LC_ALL=C sort -u)
  if ((${#cmds[@]})); then
    local all
    all=$(printf ' && %s' "${cmds[@]}")
    echo "${all# && }"
    return
  fi
  # A step without a name is called "Run <its first line>". Only plain words: it runs in a shell.
  if [[ "$step" =~ ^Run\ ((cargo|scripts/[A-Za-z0-9_./-]+\.sh)( [A-Za-z0-9_.=/,:-]+)*)$ ]]; then
    echo "${BASH_REMATCH[1]}"
    return
  fi
  : "$job"
}

# Text that goes into the report: no escapes, no backticks (it sits in a code block), at most $2
# lines, the error lines when there are any, else the last ones.
excerpt() {
  local text key
  text=$(plain "$1" | sed -E 's/^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z //' | tr '`' "'")
  # An error, a RustSec id, a panic and the message on the line after it; each line once.
  key=$(grep -E -A1 '(^|[^:])error(\[[a-z0-9-]+\])?: |panicked at' <<<"$text" |
    grep -v -e '^--$' -e '^[[:space:]]*$' -e 'stack backtrace:' | awk '!seen[$0]++' || true)
  key+=$'\n'$(grep -E 'ID: ' <<<"$text" | awk '!seen[$0]++' || true)
  if [[ -n "${key//[[:space:]]/}" ]]; then grep -v '^$' <<<"$key" | head -n "${2:-15}"; return; fi
  tail -n "${2:-15}" <<<"$text"
}

# An excerpt in a code block, or nothing when it is empty.
block() {
  local t
  t=$(excerpt "$1" "$2")
  [[ -n "${t//[[:space:]]/}" ]] || return 0
  echo
  printf '```text\n%s\n```\n' "$t"
}

# The jobs it reruns: "<workflow file>/<job> <env it copies> <env it leaves out>", comma-separated,
# `-` for none. The copied values are read from the workflow file at the red commit; a job whose
# workflow sets anything else, or adds services, a container, a matrix or features, is inferred.
REPLAYABLE=(
  "ci/static - EVENT,TLA"
  "ci/test PBT_FAILURE_DIR,PBT_SEED EVENT,RELEASE"
)

# replay <workflow.yml> <job>: the environment to rerun the job's check with, "K=V" per line, or
# (exit 1) why it can't be rerun as the workflow runs it.
replay() {
  local file=$1 job=$2 key e c i copy="" ignore="" found="" block k v envs=""
  key="$(basename "$file" | sed -E 's/\.ya?ml$//')/$job"
  for e in "${REPLAYABLE[@]}"; do
    read -r e c i <<<"$e"
    if [[ "$e" == "$key" ]]; then found=1 copy=",$c," ignore=",$i,"; fi
  done
  [[ -n "$found" ]] || { echo "explain-red doesn't rerun $key"; return 1; }
  block=$(awk -v j="$job" '/^[^ #]/ { jobs = ($0 ~ /^jobs:/); next }
    jobs && /^  [^ #]/ { on = (index($0, "  " j ":") == 1) } jobs && on' "$file")
  [[ -n "$block" ]] || { echo "no job $job in $(basename "$file")"; return 1; }
  if grep -qE '^ +(services|container|strategy):' <<<"$block"; then
    echo "it needs services, a container or a matrix"
    return 1
  fi
  if grep -qE -- '--(all-)?features' <<<"$block"; then echo "it builds with features"; return 1; fi
  while IFS=: read -r k v; do
    k=${k//[[:space:]]/}
    v=$(sed -E "s/^ *//; s/ *(#.*)?\$//; s/^\"(.*)\"\$/\1/; s/^'(.*)'\$/\1/" <<<"$v")
    if [[ "$copy" == *",$k,"* ]]; then
      [[ "$v" != *'${{'* ]] || { echo "its $k is an expression"; return 1; }
      envs+="$k=$v"$'\n'
    elif [[ "$ignore" != *",$k,"* ]]; then
      echo "it sets $k, which explain-red doesn't know"
      return 1
    fi
  done < <(grep -E '^ +[A-Z][A-Z0-9_]*:( |$)' <<<"$block" || true)
  printf '%s' "$envs"
}

api() {
  if [[ -n "$gh_token" ]]; then GH_TOKEN=$gh_token "$GH" api "$@"; else "$GH" api "$@"; fi
}
job_log() { api --allow-escape-sequences "repos/$REPO/actions/jobs/$1/logs" 2>/dev/null || api "repos/$REPO/actions/jobs/$1/logs"; }

short() { git rev-parse --short=9 "$1"; }
subject() { git log -1 --format=%s "$1"; }

case "${1:-}" in
  command)
    (($# == 4)) || { sed -n 's/^#   //p' "$0" >&2; exit 2; }
    command_for "$2" "$3" "$4"
    exit 0
    ;;
  replay)
    (($# == 3)) || { sed -n 's/^#   //p' "$0" >&2; exit 2; }
    replay "$2" "$3"
    exit
    ;;
  '' | -h | --help)
    sed -n 's/^#   //p' "$0" >&2
    exit 2
    ;;
esac

work=$(mktemp -d)
wt_made="" reason="" verdict="" err_at="" wf_name=""
# Stops with a reason, which the report and stderr give.
die() {
  reason=$*
  exit 1
}
finish() {
  local status=$?
  if ((status)); then
    reason=${reason:-"exit $status${err_at:+ at line $err_at}"}
    say "failed: $reason"
    printf '\n**explain-red failed**: %s\n' "$reason"
  elif [[ -n "$verdict" ]]; then
    printf '\n<!-- explain-red verdict: %s %s -->\n' "$wf_name" "$verdict"
  fi
  if [[ -n "$wt_made" ]]; then git worktree remove --force "$wt_made" >/dev/null 2>&1 || true; fi
  rm -rf "$work"
}
trap finish EXIT
trap 'err_at=${err_at:-$LINENO}' ERR

RUN=$1
[[ "$RUN" =~ ^[0-9]+$ ]] || die "the run id must be a number: $RUN"
if [[ -z "${REPO:-}" ]]; then
  REPO=$(git remote get-url origin | sed -E 's#^(https://github.com/|git@github.com:)##; s#\.git$##')
fi

api "repos/$REPO/actions/runs/$RUN" >"$work/run.json" || die "can't read run $RUN of $REPO"
wf_name=$(jq -r .name "$work/run.json")
wf_id=$(jq -r .workflow_id "$work/run.json")
red=$(jq -r .head_sha "$work/run.json")
red_at=$(jq -r .created_at "$work/run.json")
branch=$(jq -r .head_branch "$work/run.json")
wf_path=$(jq -r .path "$work/run.json")
wf_file=$(sed -E 's#.*/##; s#\.ya?ml$##' <<<"$wf_path")
run_url="https://github.com/$REPO/actions/runs/$RUN"

# Only a push to this repository's main, at a commit on main: the checks run that commit's code.
event=$(jq -r .event "$work/run.json")
from=$(jq -r '.head_repository.full_name // ""' "$work/run.json")
if [[ "$event" != push || "$branch" != main || "$from" != "$REPO" ]]; then
  die "refused: run $RUN is a $event of $from:$branch, not a push to $REPO's main"
fi
git fetch -q origin +refs/heads/main:refs/remotes/origin/main 2>/dev/null || say "can't fetch origin/main: using the clone's"
if ! { git cat-file -e "$red^{commit}" 2>/dev/null && git merge-base --is-ancestor "$red" origin/main; }; then
  die "refused: the run's commit $red is not on origin/main in this clone"
fi

echo "## $wf_name is red on $branch: [run $RUN]($run_url)"
echo
echo "Red commit: $(short "$red") $(subject "$red")"

# Failed jobs and steps.
api "repos/$REPO/actions/runs/$RUN/jobs?per_page=100&filter=latest" >"$work/jobs.json"
# Fields split on \x1f, not a tab: read merges adjacent tabs, which loses an empty field.
jq -r '.jobs[] | select(.conclusion == "failure") | [(.id | tostring), .name, ((.labels // []) | join(" ")),
  ([.steps[]? | select(.conclusion == "failure") | .name] | first // "")] | join("\u001f")' "$work/jobs.json" >"$work/failed"
# CI's `ci` job only sums up the others: drop it when another job failed.
if grep -qv $'^[0-9]*\x1fci\x1f' "$work/failed"; then
  grep -v $'^[0-9]*\x1fci\x1f' "$work/failed" >"$work/failed.x" || true
  mv "$work/failed.x" "$work/failed"
fi
if [[ ! -s "$work/failed" ]]; then
  echo
  echo "No job of this run failed (cancelled or still running?): nothing to explain."
  verdict="nothing-failed $red"
  exit 0
fi

host=$(this_host)
# The workflow as it ran: its file at the red commit, under its own name (replay keys on it).
mkdir "$work/wf"
git show "$red:$wf_path" >"$work/wf/${wf_path##*/}" 2>/dev/null || : >"$work/wf/${wf_path##*/}"
# A check, its kind (tests: a nextest run of main's failed tests) and the job it reruns.
checks=() kinds=() ran_jobs=() not_here=() all_tests=""
echo
echo "Failed:"
while IFS=$'\x1f' read -r id name labels step; do
  job_log "$id" >"$work/log.$id" || : >"$work/log.$id"
  tests=$(failed_tests "$work/log.$id")
  all_tests+="$tests"$'\n'
  echo "- job \`$name\`, step \`${step:-?}\`${tests:+, tests: $(awk '{print $2}' <<<"$tests" | paste -sd, - | sed 's/,/, /g')}"
  needs=$(host_of "$name $labels")
  if [[ "$needs" != linux && "$needs" != "$host" ]]; then
    not_here+=("\`$name\`: it needs $needs")
    continue
  fi
  if ! envs=$(replay "$work/wf/${wf_path##*/}" "$name"); then
    not_here+=("\`$name\`: $envs")
    continue
  fi
  kind=plain c=${EXPLAIN_RED_CHECK:-}
  if [[ -z "$c" ]]; then
    c=$(command_for "$name" "$step" "$work/log.$id")
    [[ "$c" != "cargo nextest run "* ]] || kind=tests
  fi
  if [[ -z "$c" ]]; then
    not_here+=("\`$name\`: no command known for step '${step:-?}'")
    continue
  fi
  pre=""
  while read -r e; do [[ -z "$e" ]] || pre+="export $(printf '%q' "$e"); "; done <<<"$envs"
  checks+=("$pre$c") kinds+=("$kind") ran_jobs+=("\`$name\`")
done <"$work/failed"
cut -d $'\x1f' -f1 "$work/failed" | while read -r id; do cat "$work/log.$id"; done >"$work/all.log"
excerpt "$work/all.log" 200 >"$work/key.log"
all_tests=$(grep -v '^$' <<<"$all_tests" | LC_ALL=C sort -u || true)

# The last run of this workflow on main that passed, at an ancestor of the red commit.
green="" green_run=""
api "repos/$REPO/actions/workflows/$wf_id/runs?branch=$branch&event=push&status=success&created=%3C$red_at&per_page=100" >"$work/runs.json"
while IFS=$'\t' read -r gid gsha gat; do
  [[ "$gat" < "$red_at" && "$gsha" != "$red" ]] || continue
  git cat-file -e "$gsha^{commit}" 2>/dev/null || continue
  git merge-base --is-ancestor "$gsha" "$red" || continue
  green=$gsha green_run=$gid
  break
done < <(jq -r '.workflow_runs | sort_by(.created_at) | reverse | .[] | [.id, .head_sha, .created_at] | @tsv' "$work/runs.json")
if [[ -z "$green" ]]; then
  echo
  echo "No earlier green run of $wf_name on $branch at an ancestor of the red commit: nothing to compare with."
  verdict="no-green $red"
  exit 0
fi
git rev-list --first-parent --reverse "$green..$red" >"$work/merges"
n=$(wc -l <"$work/merges" | tr -d ' ')
echo
echo "Last green: $(short "$green") $(subject "$green") ([run $green_run](https://github.com/$REPO/actions/runs/$green_run)). Merges since: $n."
echo
while read -r m; do echo "- $(short "$m") $(subject "$m")"; done <"$work/merges"

# Runs the checks at a commit in the one work tree, without the token; the log is $work/at.<sha>.
# Sets $at: 0 passes; 1 fails (a test run: some of main's failed tests fail); 2 can't run there
# (exit 126/127, or a package cargo doesn't find: the check, or what it builds, came in later); 3
# other tests than main's fail; 4 a test run fails before any test does (it doesn't build there). A commit it can't check
# out stops the script.
wt="" at=0
cant_run='did not match any packages|package\(s\) .* not found|no matching package named'
check_at() {
  local sha=$1 i rc got
  if [[ -z "$wt" ]]; then
    wt=${EXPLAIN_RED_DIR:-$work/tree}
    if [[ ! -e "$wt/.git" ]]; then
      git worktree add -q --detach "$wt" "$sha" >&2 || die "can't make a work tree in $wt"
      [[ -n "${EXPLAIN_RED_DIR:-}" ]] || wt_made=$wt
    fi
  fi
  git -C "$wt" checkout -q --detach --force "$sha" >&2 || die "can't check out $(short "$sha") in $wt"
  say "checking $(short "$sha")"
  : >"$work/at.$sha"
  at=0
  for i in "${!checks[@]}"; do
    rc=0
    (cd "$wt" && env -u GH_TOKEN -u GITHUB_TOKEN bash -c "${checks[i]}") >"$work/at.$sha.$i" 2>&1 || rc=$?
    cat "$work/at.$sha.$i" >>"$work/at.$sha"
    ((rc)) || continue
    if ((rc == 126 || rc == 127)) || grep -qE "$cant_run" < <(plain "$work/at.$sha.$i"); then
      at=2
      return 0
    fi
    got=$(failed_tests "$work/at.$sha.$i")
    if [[ -n "$got" ]]; then
      if [[ -n "$(LC_ALL=C comm -12 <(echo "$all_tests") <(echo "$got"))" ]]; then at=1; else at=3; fi
    elif [[ "${kinds[i]}" == tests ]]; then
      at=4
    else
      at=1
    fi
    return 0
  done
}

culprit="" how=""
# "<sha> <path>:<line>" for each place in the repository the failure points at: the commit that
# last changed that line, at the red commit. Paths are trimmed from the left until one is tracked
# (a runner's absolute path, apps/reseetz/../../apps/reseetz/tests/e2e.rs).
grep -oE '[A-Za-z0-9_./-]+\.[A-Za-z]+:[0-9]+' "$work/key.log" | LC_ALL=C sort -u | head -n 50 |
  while IFS=: read -r p l; do
    while [[ -n "$p" ]] && ! git cat-file -e "$red:$p" 2>/dev/null; do
      if [[ "$p" == */* ]]; then p=${p#*/}; else p=""; fi
    done
    [[ -n "$p" ]] || continue
    s=$(git blame --porcelain --first-parent -L "$l,$l" "$red" -- "$p" 2>/dev/null | head -n 1 | cut -d' ' -f1) || true
    [[ -z "$s" ]] || echo "$s $p:$l"
  done >"$work/blame"
if ((${#checks[@]})); then
  echo
  echo "### 1. The last green commit, again"
  echo
  printf 'Checks (%s): ' "$(printf '%s, ' "${ran_jobs[@]}" | sed 's/, $//')"; printf '`%s` ' "${checks[@]}"; echo
  for x in "${not_here[@]+"${not_here[@]}"}"; do echo "Inferred, not rerun: $x."; done
  echo
  check_at "$green"
  if ((at == 2 || at == 4)); then
    echo "It can't run at $(short "$green") (a command or package it needs isn't there, or it fails before running a test), so the check came in since. It counts as passing there."
    block "$work/at.$green" 5
  elif ((at == 3)); then
    echo "It fails at $(short "$green"), but not in the tests that failed on main: it can't run there, so this can't tell what changed."
    echo
    echo '```text'
    excerpt "$work/at.$green" 20
    echo '```'
    verdict="other-tests $green"
    exit 0
  elif ((at == 1)); then
    echo "It fails at $(short "$green") too, where $wf_name passed before: **something outside the repository changed** (an advisory, a tool, a service, the runner). No merge is to blame."
    echo
    echo '```text'
    excerpt "$work/at.$green" 20
    echo '```'
    verdict="outside $green"
    exit 0
  else
    echo "It passes at $(short "$green")."
  fi
  echo
  echo "### 2. The first failing merge"
  echo
  check_at "$red"
  if ((at == 2 || at == 3 || at == 4)); then
    if ((at == 2 || at == 4)); then
      echo "It can't run at the red commit $(short "$red") either (a command or package it needs isn't there, or it fails before running a test): this can't tell which merge."
    else
      echo "It fails at the red commit $(short "$red"), but not in the tests that failed on main: this can't tell which merge."
    fi
    block "$work/at.$red" 10
    verdict="cant-run $red"
    exit 0
  elif ((at == 1)); then
    # Bisect: merges[lo] passes (-1 is the green commit), merges[hi] fails. A merge where the
    # check or its package isn't there yet, or where other tests fail, counts as passing: main's
    # failure isn't there yet. One that doesn't build counts as failing: a later merge that fixes
    # the build must not be named for main's failure.
    lo=-1 hi=$((n - 1)) runs=2
    while ((hi - lo > 1)); do
      mid=$(((lo + hi) / 2))
      m=$(sed -n "$((mid + 1))p" "$work/merges")
      runs=$((runs + 1))
      check_at "$m"
      if ((at == 1 || at == 4)); then hi=$mid; else lo=$mid; fi
    done
    culprit=$(sed -n "$((hi + 1))p" "$work/merges")
    echo "It fails at the red commit. The first failing merge: **$(short "$culprit") $(subject "$culprit")** ($n merge(s), $runs runs)."
    echo
    echo '```text'
    excerpt "$work/at.$culprit" 15
    echo '```'
  else
    if ((${#not_here[@]})); then
      echo "It passes at the red commit $(short "$red"): **the failure of $(printf '%s, ' "${ran_jobs[@]}" | sed 's/, $//') doesn't reproduce**. A flaky test or the runner, not a merge. The jobs above it didn't rerun may still have failed for a merge."
    else
      echo "It passes at the red commit $(short "$red"): **the failure doesn't reproduce**. A flaky test or the runner, not a merge."
    fi
    echo
    echo '```text'
    excerpt "$work/all.log" 15
    echo '```'
    verdict="flaky $red"
    exit 0
  fi
else
  echo
  echo "### 1, 2. Inferred, not rerun"
  echo
  for x in "${not_here[@]+"${not_here[@]}"}"; do echo "- Inferred, not rerun: $x."; done
  echo
  if ((n == 1)); then
    culprit=$(cat "$work/merges") how="the only merge in the range"
  else
    while read -r _ t; do
      [[ -n "$t" ]] || continue
      m=$(git log --first-parent --reverse --format=%H -S "fn ${t##*::}" "$green..$red" | head -n 1)
      if [[ -n "$m" ]]; then culprit=$m how="added the failed test \`${t##*::}\`"; break; fi
    done <<<"$all_tests"
  fi
  if [[ -n "$culprit" ]]; then
    echo "Inferred from the history: $(short "$culprit") $(subject "$culprit") ($how). Run the job at the merges to confirm: \`scripts/ci/dispatch.sh $wf_file <job> <sha>\`."
  else
    echo "Can't tell which of the $n merges without running the job at them: \`scripts/ci/dispatch.sh $wf_file <job> <sha>\` (docs/ci.md)."
    verdict="unknown $green..$red"
    exit 0
  fi
fi

# 3. Why the pull request was green.
verdict="culprit $culprit"
echo
echo "### 3. Why its pull request was green"
echo
while read -r _ t; do
  [[ -n "$t" ]] || continue
  if [[ -n "$(git log -1 --format=%H -S "fn ${t##*::}" "$culprit^..$culprit")" ]]; then
    echo "- The failed test \`${t##*::}\` is new in this merge."
  fi
done <<<"$all_tests"
api "repos/$REPO/commits/$culprit/pulls" >"$work/pulls.json" || echo '[]' >"$work/pulls.json"
pr=$(jq -r 'first // {} | .number // empty' "$work/pulls.json")
if [[ -z "$pr" ]]; then
  echo "- $(short "$culprit") came from no pull request: it was pushed to $branch."
  exit 0
fi
pr_head=$(jq -r 'first | .head.sha' "$work/pulls.json")
api "repos/$REPO/actions/runs?head_sha=$pr_head&per_page=100" >"$work/pr-runs.json"
pr_run=$(jq -r --arg w "$wf_name" '[.workflow_runs[] | select(.name == $w and ((.event | startswith("pull_request")) or .event == "merge_group"))]
  | sort_by(.created_at) | last | if . == null then empty else [.id, .created_at] | @tsv end' "$work/pr-runs.json")
if [[ -z "$pr_run" ]]; then
  ran=$(jq -r '[.workflow_runs[] | select(.event | startswith("pull_request")) | .name] | unique | join(", ")' "$work/pr-runs.json")
  echo "- #$pr never ran $wf_name: its checks were ${ran:-none}. $wf_name runs only after a merge, so this is the first time the change met it."
  exit 0
fi
IFS=$'\t' read -r pr_run_id pr_run_at <<<"$pr_run"
api "repos/$REPO/actions/runs/$pr_run_id/jobs?per_page=100&filter=latest" >"$work/pr-jobs.json"
cut -d $'\x1f' -f2 "$work/failed" | while read -r name; do
  c=$(jq -r --arg n "$name" '[.jobs[] | select(.name == $n) | .conclusion] | first // "absent"' "$work/pr-jobs.json")
  case "$c" in
    success) ;;
    absent | skipped | null) echo "- #$pr's $wf_name run ([$pr_run_id](https://github.com/$REPO/actions/runs/$pr_run_id)) didn't run \`$name\` ($c): the change skipped it." ;;
    *) echo "- #$pr's own run of \`$name\` ended $c, and it merged anyway ([$pr_run_id](https://github.com/$REPO/actions/runs/$pr_run_id))." ;;
  esac
done
# The pull request's run tested it on main as main was when the run started.
base=$(git rev-list -1 --first-parent --before="$pr_run_at" "$culprit^")
git rev-list --first-parent --reverse "$base..$culprit^" >"$work/unseen"
if [[ ! -s "$work/unseen" ]]; then
  echo "- #$pr's run ([$pr_run_id](https://github.com/$REPO/actions/runs/$pr_run_id)) tested it on $(short "$base"), the main it merged onto: nothing changed underneath it."
  exit 0
fi
echo "- #$pr's last $wf_name run ([$pr_run_id](https://github.com/$REPO/actions/runs/$pr_run_id), $pr_run_at) tested it on main at $(short "$base"). $(wc -l <"$work/unseen" | tr -d ' ') merge(s) landed before it that the run never saw:"
git diff --name-only "$culprit^" "$culprit" >"$work/changed"
named=0
while read -r u; do
  why=""
  at=$(awk -v s="$u" '$1 == s { print $2 }' "$work/blame" | paste -sd, - | sed 's/,/, /g')
  if [[ -n "$at" ]]; then
    why="wrote $at, where the failure points"
  else
    while read -r f; do
      [[ -n "$f" ]] || continue
      if grep -qF "$f" "$work/key.log"; then why="changes $f, which the failure names"; break; fi
      if [[ -z "$why" ]] && grep -qxF "$f" "$work/changed"; then why="changes $f, as #$pr does"; fi
    done < <(git diff --name-only "$u^" "$u")
  fi
  if [[ -n "$why" ]]; then named=1; echo "  - **$(short "$u") $(subject "$u")**: $why"; else echo "  - $(short "$u") $(subject "$u")"; fi
done <"$work/unseen"
((named)) || echo "  None of them touches a file the failure names or #$pr changes."
