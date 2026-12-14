#!/usr/bin/env bash
# Table test for fragment.sh: expected exit status, labels, PR body, then the changed paths.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0
# A checkout with the only fragment that exists.
checkout=$(mktemp -d)
trap 'rm -rf "$checkout"' EXIT
mkdir "$checkout/changelog.d"
touch "$checkout/CHANGELOG.md" "$checkout/changelog.d/retry.fixed.md"
cd "$checkout"
check() {
  local want=$1 labels=$2 body=$3 got=0
  shift 3
  printf '%s\n' "$@" | LABELS=$labels PR_BODY=$body AUTHOR=someone "$here/fragment.sh" >/dev/null 2>&1 || got=$?
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: [$labels] [$body] $* -> exit $got, want $want" >&2
    fail=1
  fi
}
check 0 "" "" docs/ci.md scripts/lint.sh .github/workflows/ci.yml
check 0 "" "" apps/reseetz/tests/e2e.rs
check 0 "" "" web/test/x.test.ts web/e2e/a.spec.ts # strip:web
check 0 "" "" crates/reseetz-testkit/src/lib.rs
check 1 "" "" crates/reseetz-core/src/retry.rs
check 1 "" "" web/src/routes/index.tsx # strip:web
check 1 "" "" desktop/src/main.rs # strip:desktop
check 1 "" "" apps/reseetz/src/main.rs changelog.d/README.md
check 0 "" "" crates/reseetz-core/src/retry.rs changelog.d/retry.fixed.md
check 1 "" "" crates/reseetz-core/src/retry.rs changelog.d/moved-away.fixed.md docs/moved-away.md
check 0 "" "" crates/reseetz-core/Cargo.toml CHANGELOG.md
check 0 "bug,no-changelog" "" crates/reseetz-core/src/retry.rs
check 1 "no-changelog-please" "" crates/reseetz-core/src/retry.rs
check 0 "" $'Refactor.\r\n\r\nNo changelog: internal rename only.' crates/reseetz-core/src/retry.rs
# A body longer than a pipe holds.
check 0 "" "No changelog: internal."$'\n'"$(printf 'x%.0s' {1..70000})" crates/reseetz-core/src/retry.rs
check 1 "" "No changelog:" crates/reseetz-core/src/retry.rs
check 1 "" "This has no changelog: really" crates/reseetz-core/src/retry.rs
# Dependabot's bumps are exempt.
printf 'crates/reseetz-core/Cargo.toml\n' | AUTHOR='dependabot[bot]' "$here/fragment.sh" >/dev/null || { echo "FAIL: dependabot" >&2; fail=1; }
# The fragments themselves are well formed (scripts/release/changelog.sh check).
(cd "$here/../.." && bash scripts/release/changelog.sh check) || fail=1
[[ $fail == 0 ]] && echo "fragment.sh: ok"
exit $fail
