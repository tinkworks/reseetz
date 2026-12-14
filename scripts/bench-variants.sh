#!/usr/bin/env bash
# Compares build variants the way docs/benchmarks.md asks: a fresh CARGO_TARGET_DIR per variant
# (built once before timing), a warm-up run, variants alternated over several rounds, medians,
# and the host's load recorded. Each variant is a space-separated list of VAR=value settings.
#
#   scripts/bench-variants.sh [-r ROUNDS] [-n RUNS] [-p PREPARE] [-c CONCLUDE] -- CMD -- VARIANT...
#   scripts/bench-variants.sh -p 'echo "// b $RANDOM" >> crates/reseetz-core/src/lib.rs' \
#     -c 'git checkout -q -- crates/reseetz-core/src/lib.rs' -- 'cargo test --workspace --no-run -q' -- \
#     'RESEETZ_DEFAULT=1' 'CARGO_PROFILE_DEV_CODEGEN_UNITS=16'
#
# Compare against cargo's real default with a variable nothing reads (RESEETZ_DEFAULT=1 above). Naming the
# default value isn't the same: CARGO_PROFILE_DEV_CODEGEN_UNITS=256 also applies to dependencies,
# which get 16 by default.
#
# Writes hyperfine JSON per variant and round to ${OUT:-target/bench-variants} (a directory of its
# own: it refuses one that holds anything else, since it clears earlier results), prints each
# variant's median and range over all rounds, and the load average before and after. hyperfine
# runs CMD without a shell: wrap it in `sh -c '...'` if it needs expansion.
set -euo pipefail
rounds=2 runs=3 prepare=true conclude=true
while getopts r:n:p:c: o; do
  case $o in r) rounds=$OPTARG ;; n) runs=$OPTARG ;; p) prepare=$OPTARG ;; c) conclude=$OPTARG ;; *) exit 2 ;; esac
done
shift $((OPTIND - 1))
[[ "${1:-}" == -- ]] && shift
cmd=${1:?command}; shift
[[ "${1:-}" == -- ]] && shift
(($# >= 2)) || { echo "need at least two variants" >&2; exit 2; }
command -v hyperfine >/dev/null || { echo "hyperfine not found (cargo binstall hyperfine)" >&2; exit 1; }
out=${OUT:-target/bench-variants}; mkdir -p "$out"
# OUT is this script's alone: the cleanup below deletes by pattern, so refuse a directory that
# holds anything else (OUT=. would otherwise take a `target-2` of yours with it).
for f in "$out"/* "$out"/.[!.]*; do
  [[ -e $f ]] || continue
  [[ ${f##*/} =~ ^(v[0-9]+-r[0-9]+\.json|target-[0-9]+)$ ]] && continue
  echo "OUT=$out holds ${f##*/}, which bench-variants didn't write: use a directory of its own" >&2
  exit 2
done
# Earlier invocations' results and target dirs would be pooled with, or warm, this one's.
rm -rf "${out:?}"/v*-r*.json "${out:?}"/target-[0-9]*
dir_of() { echo "$out/target-$1"; }
echo "load before: $(cut -d' ' -f1-3 /proc/loadavg 2>/dev/null || uptime)"
i=0
for v in "$@"; do
  # Built once untimed, so round 1 doesn't pay for the dependencies.
  read -ra vars <<<"$v"
  env "${vars[@]}" CARGO_TARGET_DIR="$(dir_of $i)" bash -c "$cmd" >/dev/null 2>&1 || true
  i=$((i + 1))
done
for r in $(seq "$rounds"); do
  i=0
  for v in "$@"; do
    read -ra vars <<<"$v"
    env "${vars[@]}" CARGO_TARGET_DIR="$(dir_of $i)" hyperfine --runs "$runs" --warmup 1 --style none \
      --prepare "$prepare" --conclude "$conclude" --export-json "$out/v$i-r$r.json" "$cmd" >/dev/null
    i=$((i + 1))
  done
done
echo "load after: $(cut -d' ' -f1-3 /proc/loadavg 2>/dev/null || uptime)"
i=0
for v in "$@"; do
  python3 -I - "$out" "$i" "$v" <<'PY'
import glob, json, statistics, sys
out, i, v = sys.argv[1:]
w = sorted(m["time_wall_clock"]["value"] for f in glob.glob(f"{out}/v{i}-r*.json")
           for r in json.load(open(f))["results"] for m in r["measurements"])
print(f"{v}: median {statistics.median(w):.2f} s, range {w[0]:.2f}-{w[-1]:.2f} s, {len(w)} runs")
PY
  i=$((i + 1))
done
