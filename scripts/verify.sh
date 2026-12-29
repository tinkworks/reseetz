#!/usr/bin/env bash
# The formal checks (docs/verification.md): tlala on the TLA+ specs in docs/verification/, loom on
# the modules with `cfg(loom)` tests, Kani on the crates with `cfg(kani)` harnesses. CI runs
# `--require`; locally a missing tool prints what was skipped.
#
#   scripts/verify.sh [--require] tla               each <Spec>.cfg: the safety configs PRs run
#   scripts/verify.sh [--require] tla-all           every config, the nightly <Spec>.<name>.cfg too
#   scripts/verify.sh [--require] loom              each crate's `loom_tests`, under --cfg loom
#   scripts/verify.sh [--require] kani [crate...]   Kani harnesses (default: every crate with one)
#
# tla and tla-all download the pinned tlala (ci/tools.txt, SHA-256 in ci/tools.sha256,
# https://github.com/tinkworks/tlala) to target/tools/ on first use, or set TLALA to one. Kani: `cargo install
# --locked kani-verifier@<ci/tools.txt version> && cargo kani setup`. Everything they write goes
# under target/: builds in target/loom and target/kani.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

require=false
if [[ "${1:-}" == --require ]]; then
  require=true
  shift
fi
cmd=${1:-}
shift || true

missing() {
  if $require; then
    echo "$1: $2 not installed" >&2
    exit 1
  fi
  echo "$1: skipped ($2 not installed)"
  exit 0
}

# tlala on each config; its exit status is non-zero on a violation, a deadlock or a spec it can't check.
tla() {
  local all=$1 bin=${TLALA:-} cfg base spec failed=0 checked=0
  if [[ -z "$bin" ]]; then
    bin=$(scripts/ci/pinned-binary.sh tinkworks/tlala) || { echo "tla: no tlala" >&2; exit 1; }
  fi
  for cfg in docs/verification/*.cfg; do
    [[ -e "$cfg" ]] || continue
    base=$(basename "$cfg" .cfg)
    spec=${base%%.*}
    [[ "$base" == "$spec" || "$all" == true ]] || continue
    echo "== tlala check $cfg"
    checked=$((checked + 1))
    # On a violation it prints the counterexample.
    "$bin" check "docs/verification/$spec.tla" --config "$cfg" 2>&1 || failed=1
  done
  ((checked)) || { echo "tla: no config to check in docs/verification/" >&2; return 1; }
  return $failed
}

# Crates whose Cargo.toml or src names a cfg: loom (its dev-dependency) or kani (harnesses).
crates_with() {
  local pattern=$1 where=$2 dir
  for dir in crates/*/ apps/*/; do
    dir=${dir%/}
    grep -rqsE "$pattern" "$dir/$where" && basename "$dir"
  done
}

case "$cmd" in
  tla | tla-all)
    if [[ "$cmd" == tla-all ]]; then tla true; else tla false; fi
    ;;
  loom)
    # The loom dev-dependency, not the workspace-wide `check-cfg` line every crate may repeat.
    mapfile -t crates < <(crates_with "^\\[target\\.'cfg\\(loom\\)'\\.dev-dependencies\\]" Cargo.toml)
    [[ ${#crates[@]} -gt 0 ]] || echo "loom: no crate has the loom dev-dependency, so there is nothing to run"
    for c in "${crates[@]}"; do
      echo "== loom $c"
      # Its own target dir: --cfg loom changes every unit's flags, so it would evict the main build.
      RUSTFLAGS="${RUSTFLAGS:-} --cfg loom" cargo test --locked -p "$c" --lib --target-dir target/loom -- loom_tests || exit 1
    done
    ;;
  kani)
    command -v cargo-kani >/dev/null || missing kani cargo-kani
    crates=("$@")
    [[ ${#crates[@]} -gt 0 ]] || mapfile -t crates < <(crates_with 'cfg\(.*\bkani\b' src)
    for c in "${crates[@]}"; do
      echo "== kani $c"
      cargo kani -p "$c" --target-dir target/kani --output-format terse || exit 1
    done
    ;;
  *)
    sed -n '2,15s/^# \{0,1\}//p' "$0" >&2
    exit 2
    ;;
esac
