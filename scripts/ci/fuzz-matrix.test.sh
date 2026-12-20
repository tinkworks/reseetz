#!/usr/bin/env bash
# fuzz-matrix.sh: passes on the repository, fails on a bin missing from the matrix and on a matrix
# entry that is no bin.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

printf '[[bin]]\nname = "one"\npath = "a.rs"\n\n[[bin]]\nname = "two"\npath = "b.rs"\n' >"$tmp/Cargo.toml"
workflow() { printf 'jobs:\n  fuzz:\n    strategy:\n      matrix:\n        target:\n%s    steps:\n      - run: x\n' "$1" >"$tmp/fuzz.yml"; }

workflow $'          - one\n          - two\n'
"$here/fuzz-matrix.sh" "$tmp/Cargo.toml" "$tmp/fuzz.yml" >/dev/null || { echo "FAIL: a full matrix was refused" >&2; exit 1; }
workflow $'          - one\n'
if "$here/fuzz-matrix.sh" "$tmp/Cargo.toml" "$tmp/fuzz.yml" >"$tmp/out"; then echo "FAIL: a missing target passed" >&2; exit 1; fi
grep -q "'two'" "$tmp/out" || { echo "FAIL: the missing target is not named" >&2; exit 1; }
workflow $'          - one\n          - two\n          - three\n'
if "$here/fuzz-matrix.sh" "$tmp/Cargo.toml" "$tmp/fuzz.yml" >"$tmp/out"; then echo "FAIL: an extra target passed" >&2; exit 1; fi
"$here/fuzz-matrix.sh" >/dev/null || { echo "FAIL: the repository's matrix is incomplete" >&2; exit 1; }
echo "fuzz-matrix.sh: ok"
