#!/usr/bin/env bash
# Strips throwaway copies of HEAD and checks that what's left still holds together (docs/strip.md).
#
#   scripts/template/strip-check.sh [--no-test] [components...]
#
# Each argument is one strip (comma-separated components); the default is the presets below. For
# each, in a fresh copy of HEAD (git archive, so commit first): strip, strip again (must change
# nothing), strip.py --check (nothing of the components is left), the written rules
# (repo-rules.toml), scripts/lint.sh with the tools that are installed, then cargo check, nextest,
# cargo-deny, clippy and cargo doc, all --locked and with every feature, cargo shear when
# installed, and scripts/ci/links.py when there is one.
# --no-test stops before cargo and instead strips every component one at a time, in both orders,
# to check that the edits compose. Those checks share nothing, so they run at the same time.
# CARGO_TARGET_DIR, when set, is shared by the copies, so dependencies build once; the workspace
# crates rebuild in every copy.
set -euo pipefail
cd "$(dirname "$0")/../.."

test=true
if [[ "${1:-}" == --no-test ]]; then
  test=false
  shift
fi
presets=("$@")
if [[ ${#presets[@]} -eq 0 ]]; then
  presets=(
    "bazel,desktop,web,tunnel,fuzz,boundary-example" # a CLI and server only
    "desktop"
    "web,tunnel"
  )
fi

# The written rules, in the copy $1. Not exported: scripts/ci/repo-rules.test.sh runs in the copies.
tools=${REPO_RULES_DIR:-$PWD/target/tools}
rules() { REPO_RULES_DIR=$tools "$1/scripts/ci/repo-rules.sh" "${@:2}"; }
rules . HEAD # here first: downloads the binary the copies share
work=$(mktemp -d "${TMPDIR:-/tmp}/reseetz-strip.XXXXXX")
trap 'rm -rf "$work"' EXIT

git_q() { git -c user.name=strip-check -c user.email=strip-check@example.invalid -c commit.gpgsign=false "$@"; }

# A fresh copy of HEAD in a git repository of its own; prints its path.
copy() {
  local dir
  dir=$(mktemp -d "$work/copy.XXXXXX")
  # -m: files get the current time, not the commit time, so cargo rebuilds the workspace
  # crates instead of reusing what an earlier preset built from other sources.
  git archive HEAD | tar -x -m -C "$dir"
  (cd "$dir" && git_q init -q && git_q add -A && git_q commit -qm template)
  echo "$dir"
}

# Strips $2 in $1 twice: the second run must change nothing.
strip_twice() {
  local dir=$1 comps=$2
  python3 "$dir/scripts/template/strip.py" --drop "$comps"
  (cd "$dir" && git_q add -A && git_q commit -qm "strip $comps")
  python3 "$dir/scripts/template/strip.py" --drop "$comps"
  if [[ -n "$(cd "$dir" && git status --porcelain)" ]]; then
    (cd "$dir" && git status --short && git diff | head -50) >&2
    echo "strip-check: a second strip of $comps changed files" >&2
    return 1
  fi
}

run() {
  echo "+ $*"
  "$@"
}

preset() {
  local comps=$1 dir
  echo "== strip $comps"
  dir=$(copy)
  strip_twice "$dir" "$comps"
  python3 "$dir/scripts/template/strip.py" --drop "$comps" --check
  (
    cd "$dir"
    run rules .
    # Workflows, shell scripts and the scripts' tests, with whichever linters are installed.
    run scripts/lint.sh actionlint shellcheck scripts
    if $test; then
      run cargo check --locked --all-targets --all-features
      run cargo nextest run --locked --all-features
      run cargo deny --locked check
      run cargo clippy --locked --all-targets --all-features -- -D warnings
      # Intra-doc links into a dropped crate (CI's `lint` job builds the docs the same way).
      run env RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --all-features
      # Dependencies the strip left unused (CI's `static` job runs it too).
      if command -v cargo-shear >/dev/null; then run cargo shear; fi
      if [[ -f scripts/ci/links.py ]]; then run python3 -I scripts/ci/links.py; fi
    fi
  )
}

# Edits still apply when earlier components were stripped first (no build: the presets cover that).
one_at_a_time() {
  local order=$1 all dir comp
  all=$(python3 scripts/template/strip.py --list | grep -E '^[a-z]' | cut -d' ' -f1)
  if [[ $order == reverse ]]; then all=$(sort -r <<<"$all"); fi
  echo "== strip one at a time, $order: $(tr '\n' ' ' <<<"$all")"
  dir=$(copy)
  for comp in $all; do strip_twice "$dir" "$comp" >/dev/null; done
  python3 "$dir/scripts/template/strip.py" --drop "$(paste -sd, - <<<"$all")" --check
  rules "$dir"
}

if $test; then
  # One after another: cargo uses every core, and the copies may share a target directory.
  for comps in "${presets[@]}"; do preset "$comps"; done
  for order in forward reverse; do one_at_a_time "$order"; done
else
  pids=()
  for comps in "${presets[@]}"; do
    preset "$comps" >"$work/${#pids[@]}.log" 2>&1 &
    pids+=($!)
  done
  for order in forward reverse; do
    one_at_a_time "$order" >"$work/${#pids[@]}.log" 2>&1 &
    pids+=($!)
  done
  failed=0
  for i in "${!pids[@]}"; do
    wait "${pids[$i]}" || failed=1
    cat "$work/$i.log"
  done
  ((failed == 0)) || { echo "strip-check: failed" >&2; exit 1; }
fi
echo "strip-check: ok"
