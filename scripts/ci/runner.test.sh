#!/usr/bin/env bash
# Table test for runner.sh: the runs-on it picks and the annotation it prints, per case.
set -euo pipefail
here=$(dirname "$0")
fail=0
tmp=$(mktemp -d "${TMPDIR:-/tmp}/runner-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
# check <want output line> <want annotation prefix or -> <env assignments...>
check() {
  local want=$1 note=$2 code=0 got printed
  shift 2
  : >"$tmp/out"
  printed=$(env -i PATH="$PATH" GITHUB_OUTPUT="$tmp/out" HOME_REPO=home/repo "$@" "$here/runner.sh" macos macos-latest) || code=$?
  got=$(cat "$tmp/out")
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: $* -> output '$got', want '$want'" >&2
    fail=1
  fi
  if [[ "$note" == - && -n "$printed" ]] || [[ "$note" != - && "$printed" != "$note"* ]]; then
    echo "FAIL: $* -> printed '$printed', want '$note'" >&2
    fail=1
  fi
  if [[ -z "$want" && "$code" == 0 ]] || [[ -n "$want" && "$code" != 0 ]]; then
    echo "FAIL: $* -> exit $code" >&2
    fail=1
  fi
}
pool='["self-hosted","macOS"]'
# No pool: hosted, silently, wherever it runs.
check 'macos="macos-latest"' - REPO=home/repo
check 'macos="macos-latest"' - REPO=someone/fork
# The pool, at home, for the repository's own code.
check "macos=$pool" '::notice title=Runner pool::' POOL="$pool" REPO=home/repo
check "macos=$pool" '::notice title=Runner pool::' POOL="$pool" REPO=home/repo HEAD_REPO=home/repo
check "macos=$pool" '::notice title=Runner pool::' POOL=' [ "self-hosted" , "macOS" ] ' REPO=home/repo
# Transferred, renamed or forked with the variable set: hosted, with a warning naming both.
check 'macos="macos-latest"' '::warning title=Runner pool skipped::macos runs on macos-latest: the pool serves home/repo and this is new-owner/repo.' POOL="$pool" REPO=new-owner/repo
# A fork's pull request: hosted, with a notice.
check 'macos="macos-latest"' '::notice title=Runner pool skipped::macos runs on macos-latest: a pull request from someone/fork' POOL="$pool" REPO=home/repo HEAD_REPO=someone/fork
# A malformed variable fails the job instead of guessing.
check '' '::error title=Runner pool::' POOL='self-hosted' REPO=home/repo
check '' '::error title=Runner pool::' POOL='[]' REPO=home/repo
check '' '::error title=Runner pool::' POOL='["self-hosted",1]' REPO=home/repo
# The default home is the file, which names the repository Cargo.toml does.
home=$(tr -d '[:space:]' <"$here/../../.github/home-repository")
grep -qx "repository = \"https://github.com/$home\"" "$here/../../Cargo.toml" ||
  { echo "FAIL: .github/home-repository ($home) and Cargo.toml's repository differ" >&2; fail=1; }
exit "$fail"
