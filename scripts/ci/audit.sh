#!/usr/bin/env bash
# Runs one advisory check of the Audit workflow and says which of three things happened, so a check
# that can't run isn't reported as a vulnerable dependency (a wrong flag once hid that a
# lockfile was never checked).
#
#   scripts/ci/audit.sh <command> [args...]      e.g. audit.sh cargo deny check advisories
#
# Prints the command's output, appends it to $REPORT when set, and writes one line to $GITHUB_OUTPUT:
#   result=clean        it exited 0 (exit 0)
#   result=advisories   it failed and its output says it found some (exit 1)
#   result=broken       it failed without saying so: a wrong flag, no network, a crash (exit 2)
set -uo pipefail

[[ $# -gt 0 ]] || { echo "usage: audit.sh <command> [args...]" >&2; exit 64; }

out=$(mktemp)
trap 'rm -f "$out"' EXIT
echo "+ $*" >"$out"
"$@" >>"$out" 2>&1
rc=$?

# cargo-deny ends with "advisories FAILED"; npm-style audits with "4 vulnerabilities (1 critical, ...)".
if [[ $rc == 0 ]]; then
  result=clean
elif grep -qE '^(advisories FAILED|[0-9]+ (vulnerability|vulnerabilities) \()' < <(sed $'s/\x1b\\[[0-9;]*m//g' "$out"); then
  result=advisories
else
  result=broken
fi

cat "$out"
[[ -z "${REPORT:-}" ]] || cat "$out" >>"$REPORT"
echo "result=$result" >>"${GITHUB_OUTPUT:-/dev/stdout}"
case $result in
  clean) exit 0 ;;
  advisories) exit 1 ;;
  broken) echo "::error title=audit::exit $rc without a verdict: $*"; exit 2 ;;
esac
