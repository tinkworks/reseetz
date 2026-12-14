#!/usr/bin/env bash
# Tests for together.sh.
set -euo pipefail
together=$(cd "$(dirname "$0")" && pwd)/together.sh
tmp=$(mktemp -d)
bg=
# shellcheck disable=SC2329 # run by the trap
cleanup() {
  [[ -z $bg ]] || kill -KILL -- "$bg" 2>/dev/null || true
  [[ ! -s $tmp/grandchild ]] || kill -KILL -- "$(cat "$tmp/grandchild")" 2>/dev/null || true
  rm -rf "$tmp"
}
trap cleanup EXIT
cd "$tmp"
fail() { echo "together.test: $*" >&2; cat out >&2; exit 1; }
run() {
  local want=$1 got=0
  shift
  GITHUB_ACTIONS=${ci:-} "$together" "$@" >out 2>&1 || got=$?
  [[ $got == "$want" ]] || fail "exit $got, want $want: $*"
}

run 0 one 'echo first' two 'echo second'
grep -qx first <<<"$(grep -A1 '^== one: ok' out)" || fail "one's output isn't under its name"
grep -qx second <<<"$(grep -A1 '^== two: ok' out)" || fail "two's output isn't under its name"

# A failure, wherever it is in the list, fails the whole, and the others still run and report.
for bad in 1 2 3; do
  args=()
  for i in 1 2 3; do
    if [[ $i == "$bad" ]]; then args+=("c$i" 'echo broken >&2; exit 7'); else args+=("c$i" "touch ran-$bad-$i"); fi
  done
  run 1 "${args[@]}"
  grep -q "^== c$bad: failed, exit 7" out || fail "c$bad isn't reported"
  grep -qx broken out || fail "c$bad's stderr is missing"
  grep -qx "failed: c$bad" out || fail "the last line doesn't name c$bad"
  [[ $(find . -name "ran-$bad-*" | wc -l) -eq 2 ]] || fail "a check didn't run beside a failed one"
done
run 1 a 'exit 1' b true c 'exit 1'
grep -qx 'failed: a c' out || fail "not every failure is named"
# A command that isn't installed, and one that a signal ends, are failures.
run 1 gone no-such-command-here
# shellcheck disable=SC2016 # expanded by the check's own shell
run 1 killed 'kill -9 $$'

# They overlap: each waits for the other to have started.
meet() { echo "touch $1; for _ in \$(seq 600); do [[ -e $2 ]] && exit 0; sleep 0.05; done; exit 1"; }
run 0 a "$(meet a b)" b "$(meet b a)"

# On GitHub a passed check is folded, a failed one isn't and gets an annotation.
ci=true run 1 good 'echo fine' bad 'echo why; exit 3'
grep -q '^::group::good: ok' out || fail "no group"
grep -q '^== bad: failed' out || fail "the failed check is folded"
grep -qx '::error title=bad::bad failed (exit 3)' out || fail "no annotation"
# Output without a final newline still leaves the annotation at the start of a line.
ci=true run 1 nonl 'printf "no newline"; exit 3'
grep -qx 'no newline' out || fail "the output doesn't end its line"
grep -qx '::error title=nonl::nonl failed (exit 3)' out || fail "the annotation isn't on its own line"

# INT or TERM stops every check and what it started, and names those it stopped, with their output
# so far. The script is started under job control, since a background job of a shell without it
# ignores INT, and through perl, which puts INT back to its default: a test run from a background
# job (CI runs the script tests together) inherits INT ignored, and bash can't trap a signal that
# was ignored when it started.
waitfor() { for _ in $(seq 200); do eval "$1" && return 0; sleep 0.05; done; return 1; }
stopped() {
  local sig=$1 want=$2 got=0
  rm -f grandchild
  set -m
  # shellcheck disable=SC2016 # expanded by the check's own shell
  perl -e '$SIG{INT} = "DEFAULT"; exec @ARGV or die "exec: $!"' \
    "$together" quick 'echo fine' slow 'printf partial; sleep 300 & echo $! >grandchild; wait' >out 2>&1 &
  bg=$!
  set +m
  waitfor '[[ -s grandchild ]] && grep -q "^== quick: ok" out' || fail "the checks didn't start"
  kill -"$sig" "$bg"
  waitfor '! kill -0 "$bg" 2>/dev/null' || fail "$sig didn't end together.sh"
  wait "$bg" || got=$?
  bg=
  [[ $got == "$want" ]] || fail "exit $got after $sig, want $want"
  waitfor '! kill -0 "$(cat grandchild)" 2>/dev/null' || fail "$sig left the check's grandchild running"
  grep -qx "== slow: stopped by $sig, still running" out || fail "the running check isn't named after $sig"
  grep -qx partial out || fail "the running check's output so far is missing after $sig"
}
stopped INT 130
stopped TERM 143

run 2
run 2 name
run 2 name true other
echo "together.test: ok"
