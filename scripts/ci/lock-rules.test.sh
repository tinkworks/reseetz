#!/usr/bin/env bash
# lock-rules.sh against a fake `curl` and a fake binary: a failed download and a wrong SHA-256
# fail, and either check failing fails the script after both have run. No network.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$tmp/repo/scripts/ci" "$tmp/repo/ci" "$tmp/bin"
cp "$here/lock-rules.sh" "$here/pinned-binary.sh" "$here/tools.sh" "$tmp/repo/scripts/ci/"
# Says what it was asked, and fails the check named in FAKE_FAIL.
cat >"$tmp/lock-rules" <<'EOF'
#!/bin/sh
echo "ran $*"
case "$1" in stale) me=stale ;; *) me=change ;; esac
[ "$me" != "${FAKE_FAIL:-}" ]
EOF
chmod +x "$tmp/lock-rules"
tar -czf "$tmp/archive.tar.gz" -C "$tmp" lock-rules
cat >"$tmp/bin/curl" <<'EOF'
#!/usr/bin/env bash
[[ -z "${FAKE_CURL_FAILS:-}" ]] || exit 22
while [[ $# -gt 0 ]]; do [[ "$1" != -o ]] || { cp "$ARCHIVE" "$2"; exit 0; }; shift; done
EOF
chmod +x "$tmp/bin/curl"
export PATH="$tmp/bin:$PATH" ARCHIVE="$tmp/archive.tar.gz"

sums() {
  for t in x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin; do
    echo "$1  lock-rules-$t-v1.2.3.tar.gz"
  done >ci/tools.sha256
}
cd "$tmp/repo"
echo "lock-rules 1.2.3" >ci/tools.txt
git init -q .
commit() { git -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false commit -q --allow-empty -m "$1"; }
commit first
check() { scripts/ci/lock-rules.sh "$@" 2>&1; }

hash=$(if command -v sha256sum >/dev/null; then sha256sum "$tmp/archive.tar.gz"; else shasum -a 256 "$tmp/archive.tar.gz"; fi)
sums "${hash%% *}"
! out=$(FAKE_CURL_FAILS=1 check) || fail "a failed download must fail the job: $out"
grep -q '^::error title=lock-rules' <<<"$out" || fail "a failed download gave no error: $out"

out=$(check) || fail "the first commit: $out"
! grep -q -- '--base' <<<"$out" || fail "the first commit has nothing to compare with: $out"

commit second
out=$(check) || fail "both checks pass: $out"
grep -qx 'ran --base HEAD^1 --warn duplicate --warn source' <<<"$out" || fail "the change wasn't checked: $out"
# A long commit message, and git failing, must not read as a first commit.
printf 'long\n\n%s\n' "$(printf 'x%.0s' {1..200000})" >"$tmp/message"
git -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false commit -q --allow-empty -F "$tmp/message"
out=$(check) || fail "a long commit message: $out"
grep -q -- '--base HEAD^1' <<<"$out" || fail "a long commit message skipped the check: $out"
! out=$(GIT_DIR=/nonexistent check) || fail "git failing must fail: $out"
out=$(check origin/main) || fail "an explicit base: $out"
grep -q -- '--base origin/main' <<<"$out" || fail "the base was ignored: $out"
! out=$(FAKE_FAIL=change check) || fail "a failed change check must fail: $out"
# strip:desktop begin
! out=$(FAKE_FAIL=stale check) || fail "a stale desktop lockfile must fail: $out"
grep -q -- '--base' <<<"$out" || fail "the second check must still run: $out"
# strip:desktop end

rm -rf target
sums "$(printf '0%.0s' {1..64})"
! out=$(check) || fail "a wrong SHA-256 must fail: $out"
! grep -q '^ran ' <<<"$out" || fail "an unverified binary was run: $out"

echo "lock-rules.test.sh: ok"
