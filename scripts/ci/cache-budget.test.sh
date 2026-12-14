#!/usr/bin/env bash
# Test for cache-budget.sh against a fixed cache list (id, key, size, ref, last access).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0
no() { echo "FAIL: $*" >&2; fail=1; }

gb=1073741824
list=$(printf '%s\t%s\t%s\t%s\t%s\n' \
  11 v0-rust-test-Linux-x64-0a1b2c3d-1e2f3a4b $((2 * gb)) refs/heads/main 2026-12-01T00:00:00Z \
  12 v0-rust-test-Linux-x64-0a1b2c3d-9e8f7a6b $((2 * gb)) refs/heads/main 2026-12-10T00:00:00Z \
  13 v0-rust-lint-Linux-x64-0a1b2c3d-9e8f7a6b $((1 * gb)) refs/heads/main 2026-12-10T00:00:00Z \
  14 v0-rust-test-Linux-x64-0a1b2c3d-9e8f7a6b $((1 * gb)) refs/pull/7/merge 2026-12-11T00:00:00Z \
  15 fuzz-corpus-codec-12345678901 1000 refs/heads/main 2026-12-11T00:00:00Z \
  16 v0-rust-lint-Linux-x64-ffffffff-9e8f7a6b 1000 refs/heads/main 2026-12-01T00:00:00Z)

out=$("$here/cache-budget.sh" <<<"$list") || no "under the default 8 GB budget, want exit 0: $out"
grep -q '^Actions cache: 6.00 GB of 8.00 GB budget$' <<<"$out" || no "total: $out"
grep -q '^| v0-rust-test-Linux-x64-0a1b2c3d (refs/heads/main) | 2 | 4.00 GB |$' <<<"$out" || no "group row: $out"
[[ $(grep -c '^::warning::' <<<"$out") == 1 ]] || no "one group has a stale entry: $out"
grep -q '^::warning::v0-rust-test-Linux-x64-0a1b2c3d (refs/heads/main) holds 2 entries' <<<"$out" || no "warning: $out"
# Biggest group first.
[[ $(grep '^| v0' <<<"$out" | head -1) == *"4.00 GB |" ]] || no "sorted by size: $out"

if out=$("$here/cache-budget.sh" $((5 * gb)) <<<"$list"); then no "over a 5 GB budget, want exit 1"; fi
grep -q '^::error::the Actions cache holds 6.00 GB, over its 5.00 GB budget' <<<"$out" || no "error: $out"

# 16 differs from 13 only in its environment hash (another RUSTFLAGS): a live cache, not stale.
[[ $("$here/cache-budget.sh" --stale <<<"$list") == 11 ]] || no "the older main test entry (11) is stale, nothing else"
[[ -z $("$here/cache-budget.sh" --stale </dev/null) ]] || no "an empty cache has nothing stale"

# ci-setup's entries: one lives for each job and toolchain, whatever the lockfile and the manifests were. 0.1.0's key
# had one hash for the lockfile (21). A refused entry (24) goes once the one that replaces it (25) is there.
tc=3a6b5a26b7782a60
lock1=1111111111111111111111111111111111111111 lock2=2222222222222222222222222222222222222222
deps=$(printf '%s\t%s\t%s\t%s\t%s\n' \
  21 "deps-Linux-X64-test-$tc-$lock1$(printf '3%.0s' {1..24})" 1 refs/heads/main 2026-12-01T00:00:00Z \
  22 "deps-Linux-X64-test-$tc-$lock1-aaaaaaaaaaaaaaaa" 1 refs/heads/main 2026-12-02T00:00:00Z \
  23 "deps-Linux-X64-test-$tc-$lock2-bbbbbbbbbbbbbbbb" 1 refs/heads/main 2026-12-03T00:00:00Z \
  24 "deps-Linux-X64-test-$tc-$lock2-cccccccccccccccc" 1 refs/heads/main 2026-12-04T00:00:00Z \
  25 "deps-Linux-X64-test-$tc-$lock2-cccccccccccccccc-again" 1 refs/heads/main 2026-12-05T00:00:00Z \
  26 "deps-Linux-X64-lint-$tc-$lock1-aaaaaaaaaaaaaaaa" 1 refs/heads/main 2026-12-01T00:00:00Z \
  27 "deps-Linux-X64-test-ffffffffffffffff-$lock1-aaaaaaaaaaaaaaaa" 1 refs/heads/main 2026-12-01T00:00:00Z)
[[ $("$here/cache-budget.sh" --stale <<<"$deps" | sort | paste -sd, -) == 21,22,23,24 ]] || no "ci-setup's older entries (21 to 24) are stale: $("$here/cache-budget.sh" --stale <<<"$deps" | paste -sd, -)"

if "$here/cache-budget.sh" 8GB </dev/null 2>/dev/null; then no "a non-numeric budget is a usage error"; fi

[[ $fail == 0 ]] && echo "cache-budget.sh: ok"
exit $fail
