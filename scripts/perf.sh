#!/usr/bin/env bash
# Compares the programs that measure reseetz (docs/benchmarks.md: signing, redaction) in this checkout with those of an
# earlier commit, in turn on one machine, with perf-report at the commit that ci/tools.txt pins. Report only: a slower
# reseetz exits 0, and a comparison that couldn't be made doesn't.
#
#   scripts/perf.sh BASE
#
# PERF_RUNS (8): runs of each side. On fewer, perf-report can't decide on this many times.
set -euo pipefail
cd "$(dirname "$0")/.."
base=$(git rev-parse --verify --quiet "${1:?usage: scripts/perf.sh BASE}^{commit}") || { echo "perf.sh: no commit $1" >&2; exit 2; }
work=$(mktemp -d)
cleanup() {
  # `timeout` signals the script and then its group: a second TERM must not end this half way.
  trap '' TERM
  # Also after a failure or a timeout: what there is so far.
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" && -s "$work/result" ]]; then
    { echo '### Speed since the last nightly run'; echo '```text'; cat "$work/result"; echo '```'; } >>"$GITHUB_STEP_SUMMARY"
  fi
  git worktree remove --force "$work/main" 2>/dev/null || true
  rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 143' TERM

if git diff --quiet "$base" -- crates Cargo.toml Cargo.lock rust-toolchain.toml; then
  echo "perf.sh: nothing that these programs are built from changed since $(git rev-parse --short "$base")" | tee "$work/result"
  exit 0
fi

# perf-report has no release, so its pin is a commit, built once.
rev=$(scripts/ci/tools.sh version perf-report)
tool=$PWD/target/tools/perf-report-$rev
if [[ ! -x "$tool/bin/perf-report" ]]; then
  cargo install --quiet --locked --git https://github.com/tinkworks/perf-report --rev "$rev" --root "$tool" perf-report
fi

git worktree add --quiet --detach "$work/main" "$base"

# compare TIMES PACKAGE EXAMPLE [ARG...]: the times with TIMES in their name.
failed=0
compare() {
  local times=$1 package=$2 example=$3
  shift 3
  echo "$example $*"
  "$tool/bin/perf-report" run --runs "${PERF_RUNS:-8}" --only "$times" --main "$work/main" --change . -- \
    cargo run --quiet --locked --release -p "$package" --example "$example" -- "$@" || failed=1
  echo
}
{
  echo "reseetz at $(git rev-parse --short HEAD) against $(git rev-parse --short "$base")"
  echo
  compare ': median' reseetz-server measure_receipt
  compare '; median' reseetz-receipt measure_redaction large 100
  [[ $failed == 0 ]]
} | tee "$work/result"
