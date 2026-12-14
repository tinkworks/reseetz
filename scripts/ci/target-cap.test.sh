#!/usr/bin/env bash
# Test for target-cap.sh: a fake target dir with old (untouched) and new (touched) parts, mtimes
# set explicitly around the stamp, then each step of `enforce` and its guards.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0
no() { echo "FAIL: $*" >&2; fail=1; }

[[ -x "$here/target-cap.sh" ]] || no "target-cap.sh is not executable"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
t=$tmp/target
old=202001010000 # before the stamp: this job didn't touch it
at=202101010000  # the stamp

cap() { CARGO_TARGET_DIR="$t" "$here/target-cap.sh" "$@" 2>>"$tmp/stderr"; }
blob() { mkdir -p "$(dirname "$1")" && head -c $(($2 * 1024)) /dev/zero >"$1"; }

# A target dir: two crates' incremental state, one touched; a host profile; a cross triple not
# built this job, one built; a doc dir.
build() {
  rm -rf "$t" && mkdir -p "$t"
  echo 'Signature: 8a477f597d28d172789f06886806bc55' >"$t/CACHEDIR.TAG"
  blob "$t/debug/incremental/old_crate-1/s-a/blob" 3072
  blob "$t/debug/incremental/new_crate-2/s-b/blob" 1024
  blob "$t/debug/deps/libnew_crate.rlib" 512
  mkdir -p "$t/debug/.fingerprint"
  blob "$t/wasm32-unknown-unknown/debug/deps/libx.rlib" 2048
  mkdir -p "$t/wasm32-unknown-unknown/debug/.fingerprint"
  blob "$t/aarch64-apple-darwin/ci/deps/liby.rlib" 512
  mkdir -p "$t/aarch64-apple-darwin/ci/.fingerprint"
  blob "$t/doc/index.html" 4
  find "$t" -exec touch -t "$old" {} +
  touch -t "$at" "$t/.target-cap-stamp"
  touch "$t/debug/incremental/new_crate-2" "$t/aarch64-apple-darwin/ci/deps/liby.rlib"
  : >"$tmp/stderr"
}

# Under the cap: nothing removed.
build
cap enforce 64M || no "under the cap: want exit 0"
[[ -d "$t/debug/incremental/old_crate-1" && -d "$t/wasm32-unknown-unknown" ]] || no "under the cap: removed something"
grep -q 'under the cap' "$tmp/stderr" || no "under the cap: says so: $(cat "$tmp/stderr")"

# Over by less than the untouched incremental state: only that goes.
build
cap enforce 5M || no "incremental: want exit 0"
[[ ! -e "$t/debug/incremental/old_crate-1" ]] || no "incremental: the untouched crate's dir stays"
[[ -d "$t/debug/incremental/new_crate-2" ]] || no "incremental: removed the touched crate's dir"
[[ -d "$t/wasm32-unknown-unknown" && -f "$t/debug/deps/libnew_crate.rlib" ]] || no "incremental: removed more than incremental"
grep -q "removed 1 incremental dirs" "$tmp/stderr" || no "incremental: says what it did: $(cat "$tmp/stderr")"

# Still over after that: all of incremental/ goes, this job's too, and that is enough: the triples
# and everything else stay.
build
cap enforce 3584K || no "all incremental: want exit 0"
[[ ! -e "$t/debug/incremental" ]] || no "all incremental: incremental/ stays, or the touched crate's dir does"
[[ -d "$t/wasm32-unknown-unknown" && -d "$t/aarch64-apple-darwin" && -f "$t/debug/deps/libnew_crate.rlib" && -d "$t/doc" ]] ||
  no "all incremental: removed more than incremental/ (not emptied, no triples pruned)"
grep -q "removed 1 incremental dirs" "$tmp/stderr" || no "all incremental: untouched step first: $(cat "$tmp/stderr")"
grep -q "removed 1 incremental/ dirs, this job's too" "$tmp/stderr" || no "all incremental: says what it did: $(cat "$tmp/stderr")"
if grep -q 'emptying' "$tmp/stderr"; then no "all incremental: emptied the dir: $(cat "$tmp/stderr")"; fi

# Still over after that: the triple this job didn't build goes too, not the one it did.
build
cap enforce 2M || no "triples: want exit 0"
[[ ! -e "$t/wasm32-unknown-unknown" ]] || no "triples: the unbuilt triple stays"
[[ -d "$t/aarch64-apple-darwin" && -d "$t/debug/deps" && -d "$t/doc" ]] || no "triples: removed a built triple or a profile"
if grep -q 'emptying' "$tmp/stderr"; then no "triples: emptied the dir: $(cat "$tmp/stderr")"; fi

# Still over after all of it: empty the dir, but keep the tag that marks it as cargo's.
build
cap enforce 512K || no "wipe: want exit 0"
[[ $(ls -A "$t") == CACHEDIR.TAG ]] || no "wipe: want only CACHEDIR.TAG left: $(ls -A "$t")"

# No stamp: can't tell what was touched or built, so all of incremental/ goes, then the wipe if over.
build
rm "$t/.target-cap-stamp"
cap enforce 5M || no "no stamp: want exit 0"
grep -q 'no stamp' "$tmp/stderr" || no "no stamp: says so: $(cat "$tmp/stderr")"
[[ ! -e "$t/debug/incremental" && -d "$t/wasm32-unknown-unknown" ]] || no "no stamp: want incremental/ gone, triples kept"
build
rm "$t/.target-cap-stamp"
cap enforce 512K || no "no stamp, wipe: want exit 0"
[[ $(ls -A "$t") == CACHEDIR.TAG ]] || no "no stamp, wipe: want the wipe"

# stale-triples alone: only the unbuilt triple; nothing without a stamp.
build
[[ $(cap stale-triples) == "$t/wasm32-unknown-unknown" ]] || no "stale-triples: got '$(cap stale-triples)'"
rm "$t/.target-cap-stamp"
[[ -z $(cap stale-triples) ]] || no "stale-triples without a stamp: want none"

# Guards: a dir cargo didn't make, and a symlinked target dir, are left alone.
build
rm "$t/CACHEDIR.TAG"
cap enforce 1K || no "untagged: want exit 0"
[[ -d "$t/debug" ]] || no "untagged: removed from a dir without CACHEDIR.TAG"
build
mv "$t" "$tmp/real"
ln -s "$tmp/real" "$t"
cap enforce 1K || no "symlink: want exit 0"
[[ -d "$tmp/real/debug" ]] || no "symlink: removed through the link"
rm "$t"

# stamp makes the dir and the stamp.
cap stamp || no "stamp: want exit 0"
[[ -f "$t/.target-cap-stamp" ]] || no "stamp: no stamp file"

# Bad caps are usage errors, not a cap of zero.
for c in '' 10T -5 1.5G 99999999999; do
  if cap enforce "$c"; then no "cap '$c': want a usage error"; fi
done
[[ -d "$t" ]] || no "a bad cap removed the target dir"

[[ $fail == 0 ]] && echo "target-cap.sh: ok"
exit $fail
