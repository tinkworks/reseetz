#!/usr/bin/env bash
# The formal checks (docs/verification.md): TLC on the TLA+ specs in docs/verification/, loom on
# the modules with `cfg(loom)` tests, Kani on the crates with `cfg(kani)` harnesses. CI runs
# `--require`; locally a missing tool prints what was skipped.
#
#   scripts/verify.sh [--require] tla               each <Spec>.cfg: the safety configs PRs run
#   scripts/verify.sh [--require] tla-all           every config, the nightly <Spec>.<name>.cfg too
#   scripts/verify.sh [--require] loom              each crate's `loom_tests`, under --cfg loom
#   scripts/verify.sh [--require] kani [crate...]   Kani harnesses (default: every crate with one)
#
# TLC needs java; the pinned tla2tools.jar (ci/tools.txt, SHA-256 in ci/tools.sha256) is
# downloaded to target/tools/ on first use, or set TLA2TOOLS to a jar. The pinned tlala checks each
# config after TLC; where the two differ it warns, and TLC decides. Kani: `cargo install
# --locked kani-verifier@<ci/tools.txt version> && cargo kani setup`. Everything they write goes
# under target/: TLC's state in target/tlc, builds in target/loom and target/kani.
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

# The pinned tla2tools.jar: $TLA2TOOLS, or a checked download into target/tools/.
tla_jar() {
  local v jar want got
  [[ -n "${TLA2TOOLS:-}" ]] && { echo "$TLA2TOOLS"; return; }
  v=$(scripts/ci/tools.sh version tla2tools) || return 1
  jar="target/tools/tla2tools-$v.jar"
  if [[ ! -f "$jar" ]]; then
    want=$(awk -v n="tla2tools-$v.jar" '$2 == n { print $1 }' ci/tools.sha256)
    [[ -n "$want" ]] || { echo "no SHA-256 for tla2tools-$v.jar in ci/tools.sha256" >&2; return 1; }
    mkdir -p target/tools
    curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$jar.part" \
      "https://github.com/tlaplus/tlaplus/releases/download/v$v/tla2tools.jar" || return 1
    got=$(sha256sum "$jar.part" | cut -d' ' -f1)
    [[ "$got" == "$want" ]] || { echo "tla2tools-$v.jar: SHA-256 $got, expected $want" >&2; rm -f "$jar.part"; return 1; }
    mv "$jar.part" "$jar"
  fi
  echo "$jar"
}

# A line that a passing check shows too: a warning on the run in CI.
warn() {
  if [[ "${GITHUB_ACTIONS:-}" == true ]]; then echo "::warning title=tlala::$1"; else echo "tlala: $1"; fi
}

# tlala (https://github.com/tinkworks/tlala) on a config that TLC just checked with exit status $3 and the log $4:
# the same status, and after a pass the same number of distinct states? TLC decides. A difference, a spec that tlala
# refuses, a run over 30 s or a failed download is a warning and never fails the check. Without `timeout` (stock macOS)
# nothing is compared. In the foreground tlala stays in this process group, so what stops the check stops it too.
beside() {
  local cfg=$1 spec=$2 want=$3 log=$4 base out bin status=0 tlc_states states
  base=$(basename "$cfg" .cfg)
  out="target/tlc/$base.tlala.log"
  command -v timeout >/dev/null || { warn "$cfg not compared: no timeout command"; return 0; }
  bin=$(scripts/ci/pinned-binary.sh tinkworks/tlala) || { warn "$cfg not compared: no tlala"; return 0; }
  timeout --foreground -k 5 30 "$bin" check "$spec" --config "$cfg" >"$out" 2>&1 || status=$?
  tlc_states=$(distinct "$log")
  states=$(distinct "$out")
  if [[ "$status" == "$want" && ("$want" != 0 || (-n "$states" && "$states" == "$tlc_states")) ]]; then
    echo "tlala: the same (exit $status${states:+, $states distinct states}); $(grep '^Finished in' "$out")"
    return 0
  fi
  warn "$cfg: exit $status, ${states:-no} distinct states; TLC: exit $want, ${tlc_states:-no} distinct states"
  # Marked, so that no line of it is a workflow command.
  tail -n 40 "$out" | sed 's/^/  | /'
}

# The number of distinct states in the last count that a log of TLC or tlala has.
distinct() {
  sed -nE 's/^.* states generated.*, ([0-9,]+) distinct states found.*$/\1/p' "$1" | tail -n 1 | tr -d ,
}

# TLC on each config; its exit status is non-zero on a violation, a deadlock or a bad spec.
tla() {
  local all=$1 jar cfg base spec status failed=0
  command -v java >/dev/null || missing tla java
  jar=$(tla_jar) || { echo "tla: no tla2tools.jar" >&2; exit 1; }
  for cfg in docs/verification/*.cfg; do
    base=$(basename "$cfg" .cfg)
    spec=${base%%.*}
    [[ "$base" == "$spec" || "$all" == true ]] || continue
    echo "== TLC $cfg"
    status=0
    java -XX:+UseParallelGC -cp "$jar" tlc2.TLC -workers auto \
      -metadir "target/tlc/$base" -config "$cfg" "docs/verification/$spec.tla" >"target/tlc/$base.log" 2>&1 || status=$?
    if ((status == 0)); then
      grep -E 'No error has been found|distinct states found, 0|^Finished in' "target/tlc/$base.log"
    else
      # The whole log: on a violation it ends in the counterexample trace.
      grep -v '^Picked up' "target/tlc/$base.log"
      failed=1
    fi
    beside "$cfg" "docs/verification/$spec.tla" "$status" "target/tlc/$base.log"
  done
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
    mkdir -p target/tlc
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
    sed -n '2,14s/^# \{0,1\}//p' "$0" >&2
    exit 2
    ;;
esac
