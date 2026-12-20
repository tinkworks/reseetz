#!/usr/bin/env bash
# Fails when a [[bin]] of the fuzz crate is missing from the matrix of .github/workflows/fuzz.yml, or
# the matrix names a target that is not a bin: a target outside the matrix is never built or run in CI.
#
#   scripts/ci/fuzz-matrix.sh [fuzz/Cargo.toml [.github/workflows/fuzz.yml]]
set -euo pipefail
cd "$(dirname "$0")/../.."

manifest=${1:-fuzz/Cargo.toml}
workflow=${2:-.github/workflows/fuzz.yml}

bins=$(awk '/^\[\[bin\]\]/ {bin=1; next} bin && /^name *=/ {gsub(/[" ]|name=/, ""); sub(/^name=/, ""); print; bin=0}' "$manifest" | sed 's/^name *= *//' | sort)
matrix=$(awk '/^ *target:/ {m=1; next} m && /^ *- / {print $2; next} m {exit}' "$workflow" | sort)

failed=0
while read -r name; do
  [[ -n "$name" ]] || continue
  echo "::error file=$workflow::fuzz target '$name' is a [[bin]] in $manifest but not in the matrix: add '- $name' under strategy.matrix.target"
  failed=1
done < <(comm -23 <(echo "$bins") <(echo "$matrix"))
while read -r name; do
  [[ -n "$name" ]] || continue
  echo "::error file=$workflow::matrix target '$name' is not a [[bin]] in $manifest: remove it or add the bin"
  failed=1
done < <(comm -13 <(echo "$bins") <(echo "$matrix"))
[[ -n "$bins" ]] || { echo "::error::no [[bin]] found in $manifest"; failed=1; }
exit "$failed"
