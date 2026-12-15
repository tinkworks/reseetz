#!/usr/bin/env bash
# Tests for scripts/ci/attest.sh: which PRs may use an attestation, and that a missing attestation
# or allowlist is reported, not crashed on. No network: gh is a stub. Run: bash scripts/ci/attest.test.sh
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/ci/attest.sh
source "$here/attest.sh"

failures=0
fail() {
  echo "FAIL: $*" >&2
  failures=$((failures + 1))
}

why() {
  local ref="$1"
  shift
  printf '%s\n' "$@" | ineligible "$ref"
}

[[ -z "$(why feature/x crates/reseetz-core/src/lib.rs docs/guide.md)" ]] || fail "an ordinary change is ineligible: $(why feature/x crates/reseetz-core/src/lib.rs)"
[[ -z "$(why feature/x)" ]] || fail "an empty change is ineligible"
[[ "$(why release/v1.2.3 README.md)" == "a release PR runs full CI" ]] || fail "release PR: $(why release/v1.2.3 README.md)"
for p in .github/workflows/ci.yml ci/tools.txt ci/attest-signers.txt deny.toml crates/reseetz-attest/src/lib.rs scripts/ci/changes.sh scripts/prepush.sh; do
  [[ "$(why feature/x src/a.rs "$p")" == "it changes $p (workflow or CI policy)" ]] || fail "$p is policy: $(why feature/x src/a.rs "$p")"
done
for p in Cargo.toml Cargo.lock .cargo/config.toml rust-toolchain rust-toolchain.toml; do
  [[ "$(why feature/x src/a.rs "$p")" == "it changes $p (how the verifier is built)" ]] || fail "$p builds the verifier: $(why feature/x src/a.rs "$p")"
done
[[ -z "$(why feature/x scripts/release/release.sh crates/reseetz-core/Cargo.toml)" ]] || fail "release scripts and another crate's manifest are covered by the statement"

tmp="$(mktemp -d "${TMPDIR:-/tmp}/reseetz-test-attest-ci.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
export GITHUB_STEP_SUMMARY="$tmp/summary" ATTEST_DIR="$tmp" REPO=o/r HEAD_REF=feature/x
# Git in a scratch repository: no host config, a fixed identity. A function, so each subshell
# sets it the same way (exporting in several subshells trips shellcheck's SC2030/SC2031).
scratch_git_env() {
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.invalid \
    GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.invalid
}
(
  scratch_git_env
  cd "$tmp" && git init -q repo && cd repo
  echo a >a.rs && git add a.rs && git commit -q -m base
  echo b >a.rs && git commit -q -am head
) || fail "scratch repository"
cd "$tmp/repo"
BASE_SHA="$(git rev-parse HEAD~1)" HEAD_SHA="$(git rev-parse HEAD)"
export BASE_SHA HEAD_SHA

# Through git: a file moved away from a listed path, and a non-ASCII name under one.
moved() {
  local from="$1" to="$2" out
  (
    scratch_git_env
    git checkout -q --detach "$HEAD_SHA" && mkdir -p "$(dirname "$from")" "$(dirname "$to")"
    seq 40 >"$from" && git add -A && git commit -q -m before && git mv "$from" "$to" && git commit -q -m after
  ) || fail "scratch commits for $from"
  out="$(BASE_SHA="$(git rev-parse HEAD~1)" HEAD_SHA="$(git rev-parse HEAD)" fetch 2>&1)"
  [[ "$out" == *"Not eligible: it changes $from ("* && "$out" == *verify=false* ]] || fail "$from moved to $to: $out"
  git checkout -q --detach "$HEAD_SHA"
}
gh() { return 1; }
(
  unset GITHUB_STEP_SUMMARY
  moved .cargo/config.toml tools/cfg/config.toml
  moved deny.toml docs/deny.toml
  moved .github/workflows/é.yml docs/e.yml
  ((failures == 0))
) || fail "a moved file kept the PR eligible"

# No refs/attest/<sha>: not attested, nothing to verify, exit 0.
gh() { return 1; }
out="$(fetch 2>/dev/null)" || fail "fetch without an attestation failed"
grep -qx 'verify=false' <<<"$out" || fail "fetch without an attestation: $out"
grep -q 'Not attested' "$tmp/summary" || fail "no not-attested summary: $(cat "$tmp/summary")"

# An attestation: written for verify, verify=true.
gh() {
  case "$*" in
    *git/ref/attest/*) echo 0123abcd ;;
    *contents/attestation?ref=0123abcd*) echo "reseetz-attest v1" ;;
    *) return 1 ;;
  esac
}
out="$(fetch 2>/dev/null)" || fail "fetch with an attestation failed"
grep -qx 'verify=true' <<<"$out" || fail "fetch with an attestation: $out"
[[ "$(cat "$tmp/attestation")" == "reseetz-attest v1" ]] || fail "attestation not saved"

# A base without an allowlist rejects before running anything.
rc=0
verify >/dev/null 2>&1 || rc=$?
[[ "$rc" == 1 ]] || fail "verify without an allowlist: want 1, got $rc"
grep -q 'base has no ci/attest-signers.txt' "$tmp/summary" || fail "no allowlist message"

# A release/* PR with more changed paths than a pipe buffer: ineligible returns before reading
# the diff, and fetch must not fail with SIGPIPE (141) from the closed pipe under pipefail (#90).
(
  scratch_git_env
  git checkout -q --detach "$HEAD_SHA"
  mkdir -p changes
  for i in $(seq 1 1200); do echo x >"changes/a-changed-file-with-a-long-name-$i.rs"; done
  git add changes && git commit -q -m many
) || fail "scratch many-files commit"
many_base="$(git rev-parse HEAD~1)" many_head="$(git rev-parse HEAD)"
if ! out="$(HEAD_REF=release/v1.2.3 BASE_SHA="$many_base" HEAD_SHA="$many_head" fetch 2>/dev/null)"; then
  fail "fetch failed for a release PR with many changed files (SIGPIPE?)"
fi
grep -qx 'verify=false' <<<"$out" || fail "release PR fetch: $out"
grep -q 'Not eligible: a release PR runs full CI' "$tmp/summary" || fail "no release-PR summary"
git checkout -q --detach "$HEAD_SHA"

if ((failures > 0)); then
  echo "attest.test: $failures failure(s)" >&2
  exit 1
fi
echo "attest.test: ok"
