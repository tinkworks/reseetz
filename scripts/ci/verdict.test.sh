#!/usr/bin/env bash
# Tests for scripts/ci/verdict.sh against a fake ci-verdict: which arguments each event plans
# with, and that its exit status is ci-verdict's. No network, no git history.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$tmp/repo/scripts/ci"
cp "$here/verdict.sh" "$tmp/repo/scripts/ci/"
cat >"$tmp/ci-verdict" <<'EOF'
#!/usr/bin/env bash
echo "ran $*"
exit "${FAKE_RC:-0}"
EOF
chmod +x "$tmp/ci-verdict"
cd "$tmp/repo"
export CI_VERDICT_BIN="$tmp/ci-verdict"

out=$(EVENT=pull_request scripts/ci/verdict.sh plan --check rust --check loom) || fail "plan: $out"
[[ "$out" == "ran plan --base HEAD^1 --check rust --check loom" ]] || fail "a pull request plans from its merge commit: $out"
for event in push merge_group workflow_dispatch repository_dispatch ""; do
  out=$(EVENT=$event scripts/ci/verdict.sh plan --check rust) || fail "plan: $out"
  [[ "$out" == "ran plan --all --check rust" ]] || fail "${event:-no event} plans everything: $out"
done

out=$(EVENT=pull_request scripts/ci/verdict.sh kani) || fail "kani: $out"
[[ "$out" == "ran kani --event pull_request --base HEAD^1" ]] || fail "PR kani: $out"
out=$(EVENT=merge_group scripts/ci/verdict.sh kani) || fail "kani: $out"
[[ "$out" == "ran kani --event merge_group --base HEAD^1" ]] || fail "merge queue kani: $out"
out=$(EVENT=push scripts/ci/verdict.sh kani) || fail "kani: $out"
[[ "$out" == "ran kani --event push --base HEAD^1" ]] || fail "push kani: $out"
for event in workflow_dispatch repository_dispatch; do
  out=$(EVENT=$event scripts/ci/verdict.sh kani) || fail "kani: $out"
  [[ "$out" == "ran kani --event $event --all" ]] || fail "$event kani: $out"
done

! out=$(EVENT=push FAKE_RC=1 scripts/ci/verdict.sh plan --check rust) || fail "red exit must pass through: $out"
! out=$(scripts/ci/verdict.sh 2>&1) || fail "no command must fail: $out"
! out=$(scripts/ci/verdict.sh nope 2>&1) || fail "unknown command must fail: $out"

echo "verdict.test.sh: ok"
