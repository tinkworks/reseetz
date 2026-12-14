#!/usr/bin/env bash
# Table test for changes.sh: each row is one expected output line (key=value), then the changed
# paths. The formal-check rows read the checkout: reseetz-core's quota.rs has loom tests.
# reseetz-tunnel has Kani harnesses. strip:tunnel
set -euo pipefail
here=$(dirname "$0")
fail=0
check() {
  local want=$1
  shift
  local got
  got=$(printf '%s\n' "$@" | "$here/changes.sh" --stdin | grep "^${want%%=*}=" || true)
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: $* -> $got, want $want" >&2
    fail=1
  fi
}
check rust=false docs/ci.md
check rust=false CHANGELOG.md LICENSE-MIT
check rust=true CONTRIBUTING.md
check rust=false web/src/main.tsx # strip:web
check rust=false .github/workflows/web.yml # strip:web
check rust=false .github/workflows/audit.yml .github/workflows/new.yml
check rust=true .github/workflows/release.yml
check rust=false scripts/ci/vm.py scripts/ci/vm.test.sh ci/vm/provision.sh
check rust=false scripts/prepush.sh .githooks/pre-push Makefile repo-rules.toml
check rust=true scripts/ci/recover.sh
check rust=true scripts/release/version.sh
check rust=true scripts/ci/vm.py crates/reseetz-core/src/lib.rs
check rust=false .github/ISSUE_TEMPLATE/bug.yml .github/pull_request_template.md
check rust=false fuzz/fuzz_targets/token_verify.rs .github/workflows/fuzz.yml # strip:fuzz
check rust=true fuzz/Cargo.toml # strip:fuzz
check rust=true .claude/skills/new-tool/files/Cargo.toml
check rust=false .github/workflows/hosts.yml .github/workflows/strip.yml changelog.d/x.fixed.md
check rust=false _typos.toml .shellcheckrc
check rust=false .bazelrc bazel/crate.bzl .github/workflows/bazel.yml docs/bazel.md # strip:bazel
check rust=false scripts/template/init.py scripts/template/check.sh .github/workflows/template.yml
check rust=false scripts/repo/labels.sh .github/labels.tsv .github/home-repository
check rust=true ci/tools.txt
check rust=true docs/benchmarks.md
check rust=true README.md
check rust=true AGENTS.md
check rust=true crates/reseetz-core/README.md
check rust=true Cargo.lock
check rust=true rust-toolchain.toml
check rust=true .cargo/config.toml
check rust=true .github/workflows/ci.yml
check rust=true scripts/ci/changes.sh
check rust=true desktop/src/main.rs # strip:desktop
check rust=true docs/ci.md crates/reseetz-core/src/lib.rs
check rust=false
check tla=true docs/verification/JobLease.cfg
check tla=true scripts/verify.sh
check tla=false docs/ci.md crates/reseetz-jobs/src/mem.rs
check loom=true crates/reseetz-core/src/quota.rs
check loom=true Cargo.lock
check loom=false crates/reseetz-core/src/retry.rs docs/verification/JobLease.tla
check kani=reseetz-tunnel crates/reseetz-tunnel/src/target.rs crates/reseetz-tunnel/src/allow.rs crates/reseetz-core/src/quota.rs # strip:tunnel
check kani= crates/reseetz-core/src/retry.rs crates/reseetz-tunnel/Cargo.toml docs/verification/JobLease.tla # strip:tunnel
check kani=reseetz-tunnel ci/tools.txt # strip:tunnel
check kani=reseetz-tunnel scripts/verify.sh # strip:tunnel
check loom=false crates/reseetz-boundary-example/Cargo.toml # strip:boundary-example
check loom=true crates/reseetz-core/Cargo.toml
check kani=
check release=false apps/reseetz/src/main.rs crates/reseetz-core/src/lib.rs
check release=false docs/ci.md README.md
check release=true scripts/release/publish.sh
check release=true apps/reseetz/src/main.rs scripts/release/set-version.sh
check release=true .github/workflows/release.yml
check release=false changelog.d/x.fixed.md
check release=false CHANGELOG.md
check release=true Cargo.toml
check release=true crates/reseetz-core/Cargo.toml
check release=true Cargo.lock
check release=true apps/reseetz/tests/e2e.rs
check release=true crates/reseetz-testkit/src/lib.rs
check release=true .github/workflows/ci.yml
check release=true scripts/leak-check.sh
check release=true scripts/ci/recover.sh
check release=true ci/tools.txt
check release=false

# What each event runs, in a throwaway repository whose only Kani crate is `proved`.
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
mkdir -p "$repo/scripts/ci" "$repo/ci" "$repo/crates/proved/src" "$repo/apps/none/src"
cp "$here/changes.sh" "$repo/scripts/ci/"
cp "$here/../../ci/paths.txt" "$repo/ci/"
echo '#[cfg(kani)] mod proofs {}' >"$repo/crates/proved/src/lib.rs"
echo 'fn main() {}' >"$repo/apps/none/src/main.rs"
commit() { git -C "$repo" add -A && git -C "$repo" -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -qm "$1"; }
event() {
  local want=$2 got
  got=$(GITHUB_OUTPUT='' EVENT=$1 "$repo/scripts/ci/changes.sh" | grep -E '^(rust|kani|release)=' | paste -sd' ' -)
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: $1 ($3) -> $got, want $want" >&2
    fail=1
  fi
}
git -C "$repo" init -q
commit first
event push "rust=true kani=proved release=true" "a repository's first commit"
echo '// edit' >>"$repo/crates/proved/src/lib.rs"
commit proved
event push "rust=true kani=proved release=true" "the last commit touched a Kani crate"
event pull_request "rust=true kani= release=false" "a PR never runs Kani"
event merge_group "rust=true kani= release=true" "nor does the merge queue"
echo '// edit' >>"$repo/apps/none/src/main.rs"
commit other
event push "rust=true kani= release=true" "the last commit touched no Kani crate"
event repository_dispatch "rust=true kani=proved release=true" "a dispatch runs every harness"
event workflow_dispatch "rust=true kani=proved release=true" "a dispatch runs every harness"
# A rename counts at its old path too: git would otherwise report only where the file went.
mkdir -p "$repo/docs"
echo '#[cfg(kani)] mod more {}' >"$repo/crates/proved/src/more.rs"
commit "a second file with harnesses"
git -C "$repo" mv crates/proved/src/lib.rs docs/moved.md
commit "code moved to docs"
event pull_request "rust=true kani= release=false" "code moved to docs/"
event push "rust=true kani=proved release=true" "code moved out of a Kani crate"
git -C "$repo" mv docs/moved.md docs/again.md
commit "docs moved"
event pull_request "rust=false kani= release=false" "a document moved within docs/"
[[ $fail == 0 ]] && echo "changes.sh: ok"
exit $fail
