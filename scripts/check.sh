#!/usr/bin/env bash
# The gates to pass before a push, in one command: format, clippy, dependency policy, tests. On a
# small VM it switches on low-disk mode first (scripts/ci/ci-setup.sh host: no incremental output or
# debuginfo, build jobs capped by RAM), prunes what a build can do without, and checks free disk
# before each build, so a full disk fails with "N GB free, need M" instead of ENOSPC mid-link.
#
#   scripts/check.sh [--no-test]     --no-test: format, clippy and deny only
set -euo pipefail
shopt -s inherit_errexit
cd "$(dirname "$0")/.."

test=true
case ${1:-} in
"") ;;
--no-test) test=false ;;
*) sed -n '7p' "$0" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac

lowdisk=$(scripts/ci/ci-setup.sh host --prefix RESEETZ_ env)
eval "$lowdisk"
scripts/ci/ci-setup.sh host --prefix RESEETZ_ status
if [[ $RESEETZ_LOW_DISK == 1 ]]; then scripts/ci/ci-setup.sh host --prefix RESEETZ_ prune; fi

echo "== fmt"
cargo fmt --all --check
echo "== clippy"
scripts/ci/ci-setup.sh host --prefix RESEETZ_ preflight
cargo clippy --all-targets -- -D warnings
echo "== deny"
if command -v cargo-deny >/dev/null; then
    cargo deny check
else
    echo "deny: skipped (cargo-deny not installed; \`make tools\`)"
fi
if $test; then
    echo "== test"
    scripts/ci/ci-setup.sh host --prefix RESEETZ_ preflight
    if command -v cargo-nextest >/dev/null; then cargo nextest run; else cargo test; fi
fi
echo "check: ok"
