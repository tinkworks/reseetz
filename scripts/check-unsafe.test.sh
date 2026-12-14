#!/usr/bin/env bash
# check-unsafe.sh in a scratch repository, with a fake repo-rules: it runs the rule `unsafe` and
# passes its failure on, and a listed crate that doesn't exist, uses no `unsafe` or lacks a boundary
# lint fails.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$tmp/scripts/ci" "$tmp/crates/edge/src"
cp "$here/check-unsafe.sh" "$tmp/scripts/"
cd "$tmp"
printf '#!/bin/sh\necho "$PWD/repo-rules"\n' >scripts/ci/pinned-binary.sh
printf '#!/bin/sh\necho "ran $*"\nexit "${FAKE_RC:-0}"\n' >repo-rules
chmod +x scripts/ci/pinned-binary.sh repo-rules

rules() {
  printf '[[forbid]]\nid = "other"\n\n[[forbid]]\nid = "unsafe"\nfiles = ["**/*.rs", "**/Cargo.toml"]\npattern = "unsafe \\\\{|unsafe_code"\n%s\n' "$1" >repo-rules.toml
}
code() { printf '#![expect(unsafe_code)]\n%s\n' "$1" >crates/edge/src/lib.rs; }
manifest() {
  cat >crates/edge/Cargo.toml <<'TOML'
[lints.rust]
unsafe_op_in_unsafe_fn = "deny"

[lints.clippy]
undocumented_unsafe_blocks = "forbid"
multiple_unsafe_ops_per_block = { level = "deny", priority = 1 }
TOML
}
# expect_fail <text the output must have>
expect_fail() {
  local out
  if out=$(scripts/check-unsafe.sh 2>&1); then fail "passed, expected: $1"; fi
  grep -qF -- "$1" <<<"$out" || fail "expected: $1; got: $out"
}

manifest
code 'fn f() { unsafe { g() } }'
rules 'allow = [{ files = "crates/edge/**", why = "test" }]'
out=$(scripts/check-unsafe.sh 2>&1) || fail "a crate with every lint failed: $out"
[[ "$out" == "ran check --rule unsafe" ]] || fail "unexpected output: $out"
for want in 1 2; do
  rc=0
  FAKE_RC=$want scripts/check-unsafe.sh >/dev/null 2>&1 || rc=$?
  [[ $rc -eq $want ]] || fail "the rule's exit code $want came back as $rc"
done

for lint in unsafe_op_in_unsafe_fn undocumented_unsafe_blocks multiple_unsafe_ops_per_block; do
  manifest
  grep -v "^$lint" crates/edge/Cargo.toml >without
  mv without crates/edge/Cargo.toml
  expect_fail "must set $lint"
  # At the right level, but in a table rustc never sees.
  printf '\n[package.metadata]\n%s = "deny"\n' "$lint" >>crates/edge/Cargo.toml
  expect_fail "must set $lint"
done
manifest
printf '\nrestriction = "allow"\n' >>crates/edge/Cargo.toml
awk '{ sub(/priority = 1/, "priority = -1") } { print }' crates/edge/Cargo.toml >negative
mv negative crates/edge/Cargo.toml
expect_fail "must set multiple_unsafe_ops_per_block"
printf '[lints]\nworkspace = true\n' >crates/edge/Cargo.toml
expect_fail "must set undocumented_unsafe_blocks"
printf '[lints.clippy]\nundocumented_unsafe_blocks = "warn"\n' >crates/edge/Cargo.toml
expect_fail "must set undocumented_unsafe_blocks"

manifest
code ''
expect_fail "uses no \`unsafe\`"
code 'fn f() { unsafe { g() } }'
for files in 'crates/gone/**' 'crates/*/**' 'crates/edge/src/**' 'crates/edge/lib.rs' '**'; do
  rules "allow = [{ files = \"crates/edge/**\", why = \"test\" }, { files = \"$files\", why = \"test\" }]"
  expect_fail "allows \`$files\`"
done

# The rule as it was before this script relied on it: it read no manifest, or knew no opt-out.
rules 'allow = [{ files = "crates/edge/**", why = "test" }]'
cp repo-rules.toml whole
awk '{ sub(/, "\*\*\/Cargo.toml"/, "") } { print }' whole >repo-rules.toml
expect_fail "must read"
awk '{ sub(/\|unsafe_code/, "") } { print }' whole >repo-rules.toml
expect_fail "must read"

# A failed download says that nothing was checked, and keeps its exit code.
rules 'allow = [{ files = "crates/edge/**", why = "test" }]'
cp scripts/ci/pinned-binary.sh pinned
printf '#!/bin/sh\nexit 3\n' >scripts/ci/pinned-binary.sh
rc=0
out=$(scripts/check-unsafe.sh 2>&1) || rc=$?
[[ $rc -eq 3 && "$out" == *"was not checked"* ]] || fail "a failed download: exit $rc: $out"
cp pinned scripts/ci/pinned-binary.sh

# No boundary crate, with the empty list that stripping the example leaves, or none at all.
for allow in 'allow = [
]' ''; do
  rules "$allow"
  scripts/check-unsafe.sh >/dev/null 2>&1 || fail "no boundary crate failed"
done
echo "check-unsafe.test.sh: ok"
