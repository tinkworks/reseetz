#!/usr/bin/env bash
# Which parts of CI a change needs, decided inside each job as its first step (not in a separate
# `changes` job: `needs:` would put a whole job in front of `test`, the critical path). A job that
# skips its steps still reports success, so required checks stay green.
#
#   EVENT=pull_request scripts/ci/changes.sh   # PR checkout (fetch-depth: 2): diffs HEAD^1..HEAD
#   scripts/ci/changes.sh --stdin < paths      # classify a list of paths (tests)
#   scripts/ci/changes.sh --needs < paths      # each path and the checks ci/paths.txt names for it
#
# Prints and appends to $GITHUB_OUTPUT:
#   rust=true|false   the Rust jobs' steps
#   tla=true|false    TLC on the TLA+ safety configs (docs/verification.md)
#   loom=true|false   the loom model tests
#   kani=<crates>     the crates whose Kani harnesses to run (space-separated; empty: none)
#   release=true|false  the e2e release-script tests (the slowest e2e tests; `test` skips them when false)
# Anything but a pull request (push to main, merge queue, dispatch, schedule) runs everything.
# Which path needs which is in ci/paths.txt. The release-script tests run on a PR only when
# something they read or run changed (`release` there).
# Kani is the exception, because installing it takes over a minute. A PR and the merge queue never run
# it. A push to main runs it for the crates its last commit changed; the nightly Properties workflow
# runs every harness, which covers the commits a coalesced run skipped. A dispatch runs every harness,
# so a red one can be bisected, and checked on a branch before it merges.
set -euo pipefail
cd "$(dirname "$0")/../.."

# The path rules (ci/paths.txt, whose header says how to read them), read once: each rule's pattern
# and the checks it names (as written: split them into words, and `-` is none).
load_rules() {
  local pat needs
  RULE_PATS=()
  RULE_NEEDS=()
  while read -r pat needs; do
    [[ -n "$pat" && "$pat" != \#* ]] || continue
    RULE_PATS+=("$pat")
    RULE_NEEDS+=("${needs%%#*}")
  done <ci/paths.txt
}

# The checks a change to path $1 needs, into NEEDS: those of the first rule that matches it, or
# `rust` when none does.
needs_of() {
  local i=0 n=${#RULE_PATS[@]}
  while ((i < n)); do
    # shellcheck disable=SC2053 # the pattern is a glob
    if [[ "$1" == ${RULE_PATS[i]} ]]; then
      NEEDS=${RULE_NEEDS[i]}
      return 0
    fi
    i=$((i + 1))
  done
  NEEDS=rust
}

# The formal checks run only when their own files change (docs/verification.md). The rules name
# a spec or its configs for TLC, and the runner and CI wiring (all three) and dependency bumps
# (loom); these read the file: one with `cfg(loom)` tests (dependency-free by rule) reruns loom, any
# source of a crate with `cfg(kani)` harnesses that crate's Kani.
# Every crate with Kani harnesses: what `kani` in a rule re-checks.
kani_crates() {
  local dir
  for dir in crates/*/src apps/*/src; do
    if grep -rqsE 'cfg\(.*\bkani\b' "$dir"; then dir=${dir%/src}; echo "kani:${dir##*/}"; fi
  done
}

# The formal checks the contents call for when path $1 changes, into FORMAL (a variable, not output:
# no subshell per path). NO_KANI=1 (a pull request) skips the search for Kani harnesses.
formal() {
  FORMAL=""
  if [[ "$1" == *.rs ]] && grep -qsE 'cfg\(.*\bloom\b' "$1"; then FORMAL=loom; fi
  # The loom dev-dependency, not the workspace-wide `check-cfg` line a crate may repeat.
  if [[ "$1" == */Cargo.toml ]] && grep -qsE "^\[target\.'cfg\(loom\)'\.dev-dependencies\]" "$1"; then FORMAL=loom; fi
  if [[ "${NO_KANI:-}" != 1 && "$1" =~ ^(crates|apps)/([^/]+)/src/ ]] && grep -rqsE 'cfg\(.*\bkani\b' "${1%%/src/*}/src"; then
    FORMAL="${FORMAL:+$FORMAL }kani:${BASH_REMATCH[2]}"
  fi
  return 0
}

classify() {
  local rust=false tla=false loom=false kani="" release=false path words f
  while IFS= read -r path; do
    [[ -n "$path" ]] || continue
    needs_of "$path"
    formal "$path"
    words=$NEEDS
    [[ " $words " != *" kani "* || "${NO_KANI:-}" == 1 ]] || words="$words $(kani_crates)"
    for f in $words $FORMAL; do
      case "$f" in
        rust) rust=true ;;
        release) release=true ;;
        tla) tla=true ;;
        loom) loom=true ;;
        kani:*) [[ " $kani " == *" ${f#kani:} "* ]] || kani="${kani:+$kani }${f#kani:}" ;;
      esac
    done
  done
  printf 'rust=%s\ntla=%s\nloom=%s\nkani=%s\nrelease=%s\n' "$rust" "$tla" "$loom" "$kani" "$release"
}

load_rules
if [[ "${1:-}" == --stdin ]]; then
  classify
  exit
fi
# Each path on stdin, a tab, and the checks the rules name for it (scripts/prepush.sh plans from them).
if [[ "${1:-}" == --needs ]]; then
  while IFS= read -r path; do
    [[ -n "$path" ]] || continue
    needs_of "$path"
    words=""
    for f in $NEEDS; do
      [[ "$f" == - ]] || words="${words:+$words }$f"
    done
    printf '%s\t%s\n' "$path" "$words"
  done
  exit
fi

# --no-renames: a rename is listed at its old path too. Without it, code moved to docs/ looks like a
# change to docs/ alone, and the Rust jobs skip.
changed() { git -c core.quotePath=false diff --name-only --no-renames HEAD^1 HEAD; }

if [[ "${EVENT:-}" == pull_request ]]; then
  # A PR checkout is the merge commit; its first parent is the base branch tip. No Kani: nothing
  # looks for harnesses.
  out=$(changed | NO_KANI=1 classify)
else
  case "${EVENT:-}" in
    push)
      # A new repository's first commit has no parent: everything in it is new.
      if git rev-parse -q --verify HEAD^1 >/dev/null; then
        paths=$(changed)
      else
        paths=$(git ls-files)
      fi
      kani=$(classify <<<"$paths" | sed -n 's/^kani=//p')
      ;;
    *_dispatch) kani=$(kani_crates | sed 's/^kani://' | paste -sd' ' -) ;;
    *) kani= ;;
  esac
  out=$(printf 'rust=true\ntla=true\nloom=true\nkani=%s\nrelease=true\n' "$kani")
fi
echo "$out"
[[ -z "${GITHUB_OUTPUT:-}" ]] || echo "$out" >>"$GITHUB_OUTPUT"
