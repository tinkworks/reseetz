#!/usr/bin/env bash
# Run several checks at the same time and report each one, in the order given: its output, how long
# it took, and an error for each that failed. Every check runs to its end, whatever the others do.
# Exits 1 if any failed. On INT or TERM, stops every check and what it started, reports those it
# stopped with their output so far, and exits 130 (INT) or 143 (TERM).
#
#   scripts/ci/together.sh <name> <command> [<name> <command>]...
#
# Each command is a string for `bash -c`, run in the current directory.
set -uo pipefail

(($# >= 2 && $# % 2 == 0)) || { sed -n 's/^#   //p' "$0" >&2; exit 2; }

logs=$(mktemp -d) || exit 1
trap 'rm -rf "$logs"' EXIT

# Each check runs in its own process group, so one signal to the group reaches everything the check
# started (`make lint-scripts` starts many scripts), and a Ctrl-C at a terminal, which goes to the
# foreground group, reaches only this script, which then stops the checks itself. `set -m` gives
# every background job its own group, led by the job's pid, in macOS's bash 3.2 and in bash 5;
# `setsid` would too, but macOS doesn't ship it.
set -m

names=() pids=()
while (($#)); do
  i=${#names[@]}
  names+=("$1")
  (
    SECONDS=0
    bash -c "$2" >"$logs/$i" 2>&1 </dev/null
    status=$?
    echo "$SECONDS" >"$logs/$i.seconds"
    exit "$status"
  ) &
  pids+=($!)
  shift 2
done

# Prints a check's output, then a newline if it doesn't end in one, so a workflow command after it
# starts a line.
output() {
  cat "$logs/$1"
  [[ -z $(tail -c 1 "$logs/$1") ]] || echo
}

report() {
  local i=$1 status=$2 name=${names[$1]} result=ok title
  ((status == 0)) || { result="failed, exit $status"; failed+=("$name"); }
  title="$name: $result ($(cat "$logs/$i.seconds" 2>/dev/null || echo "?") s)"
  # A failed check's output stays unfolded.
  if [[ "${GITHUB_ACTIONS:-}" == true && $status == 0 ]]; then
    echo "::group::$title"
    output "$i"
    echo "::endgroup::"
  else
    echo "== $title"
    output "$i"
  fi
  if [[ "${GITHUB_ACTIONS:-}" == true && $status != 0 ]]; then
    echo "::error title=$name::$name failed (exit $status)"
  fi
}

# On INT or TERM: TERM every running check's group, reap the checks, give what they started a few
# seconds to go, KILL what is left, then name each stopped check with its output so far.
reported=0
stop() {
  local sig=$1 code=$2 i running=()
  trap '' INT TERM
  for ((i = reported; i < ${#names[@]}; i++)); do
    [[ -e "$logs/$i.seconds" ]] || running+=("$i")
    kill -TERM -- "-${pids[$i]}" 2>/dev/null
  done
  for ((i = reported; i < ${#names[@]}; i++)); do wait "${pids[$i]}" 2>/dev/null; done
  for _ in $(seq 50); do
    left=0
    for i in "${running[@]+"${running[@]}"}"; do kill -0 -- "-${pids[$i]}" 2>/dev/null && left=1; done
    ((left)) || break
    sleep 0.1
  done
  for i in "${running[@]+"${running[@]}"}"; do kill -KILL -- "-${pids[$i]}" 2>/dev/null; done
  for i in "${running[@]+"${running[@]}"}"; do
    echo "== ${names[$i]}: stopped by $sig, still running"
    output "$i"
    if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
      echo "::error title=${names[$i]}::${names[$i]} stopped by $sig, still running"
    fi
  done
  echo "stopped by $sig" >&2
  exit "$code"
}
trap 'stop INT 130' INT
trap 'stop TERM 143' TERM

failed=()
for i in "${!names[@]}"; do
  status=0
  wait "${pids[$i]}" || status=$?
  report "$i" "$status"
  reported=$((i + 1))
done

if ((${#failed[@]})); then
  echo "failed: ${failed[*]}" >&2
  exit 1
fi
