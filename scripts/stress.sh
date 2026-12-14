#!/usr/bin/env bash
# Runs the tests on an overloaded host on purpose, so load flakes show up here and not by
# accident in CI. See docs/timing-tests.md.
#
#   scripts/stress.sh [cargo test selection args, e.g. -p reseetz-core]
#
# Pass 1: one-process libtest at STRESS_FACTOR x cores threads (default 16), whole binaries.
#         Fork-window flakes need other tests' threads forking in the same process.
# Pass 2: nextest at NEXTEST_FACTOR x cores threads (default 4), for timing flakes.
# Both run under a CPU + fork burner: stress-ng when installed, a shell fallback otherwise.
# STRESS_RUNS repeats both passes (default 1); STRESS_TIMEOUT bounds each pass (default 30m).
set -euo pipefail

cores=$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 2)
case "$cores" in '' | *[!0-9]*) cores=2 ;; esac
factor=${STRESS_FACTOR:-16}
nfactor=${NEXTEST_FACTOR:-4}
runs=${STRESS_RUNS:-1}
limit=${STRESS_TIMEOUT:-30m}
for v in "$factor" "$nfactor" "$runs"; do
  case "$v" in '' | *[!0-9]* | 0) echo "stress: STRESS_FACTOR, NEXTEST_FACTOR and STRESS_RUNS are positive integers" >&2; exit 2 ;; esac
done
threads=$((cores * factor))
nthreads=$((cores * nfactor))

burner_pids=()
stop_burner() {
  for p in "${burner_pids[@]}"; do kill "$p" 2>/dev/null || true; done
  for p in "${burner_pids[@]}"; do wait "$p" 2>/dev/null || true; done
  burner_pids=()
}
trap stop_burner EXIT INT TERM

start_burner() {
  if command -v stress-ng >/dev/null; then
    stress-ng --cpu "$((cores * 2))" --fork "$cores" --quiet &
    burner_pids+=("$!")
    echo "stress: burner stress-ng --cpu $((cores * 2)) --fork $cores"
    return
  fi
  local i
  for ((i = 0; i < cores * 2; i++)); do
    (while :; do :; done) &
    burner_pids+=("$!")
  done
  for ((i = 0; i < cores; i++)); do
    (while :; do /bin/true; done) &
    burner_pids+=("$!")
  done
  echo "stress: burner $((cores * 2)) busy loops + $cores fork loops (install stress-ng for a stronger one)"
}

# Build first, unloaded: the burner is for the tests, not the compiler.
cargo test --locked --no-run "$@"
have_nextest=0
command -v cargo-nextest >/dev/null && have_nextest=1

status=0
for ((run = 1; run <= runs; run++)); do
  start_burner
  echo "stress: run $run/$runs pass 1: cargo test, $threads threads on $cores cores"
  timeout "$limit" cargo test --locked "$@" -- --test-threads="$threads" || status=1
  if ((have_nextest)); then
    echo "stress: run $run/$runs pass 2: nextest, $nthreads threads on $cores cores"
    timeout "$limit" cargo nextest run --locked --no-fail-fast --test-threads="$nthreads" "$@" || status=1
  else
    echo "stress: cargo-nextest not installed; skipping pass 2 (make tools)"
  fi
  stop_burner
done
exit "$status"
