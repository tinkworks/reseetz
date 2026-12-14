#!/usr/bin/env bash
# audit.sh against what the audit tools print: clean, advisories found, and no verdict at all.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# check WANT-RESULT WANT-EXIT TOOL-EXIT OUTPUT
check() {
  local rc=0
  : >"$tmp/output"
  : >"$tmp/report"
  GITHUB_OUTPUT="$tmp/output" REPORT="$tmp/report" \
    "$here/audit.sh" bash -c 'printf "%b\n" "$1"; exit "$2"' tool "$4" "$3" >"$tmp/log" || rc=$?
  [[ "$(cat "$tmp/output")" == "result=$1" && $rc == "$2" ]] ||
    { echo "FAIL: $4 (exit $3): want $1/$2, got $(cat "$tmp/output")/$rc" >&2; exit 1; }
  grep -q . "$tmp/report" || { echo "FAIL: nothing in the report for: $4" >&2; exit 1; }
}

check clean 0 0 'advisories ok'
check clean 0 0 'No vulnerabilities found (checked 521 packages)'
check advisories 1 1 'error[vulnerability]: a bug\n\nadvisories FAILED'
check advisories 1 1 'advisories \x1b[31mFAILED\x1b[0m'
check advisories 1 1 '4 vulnerabilities (1 critical, 2 high, 1 low)'
check advisories 1 1 '1 vulnerability (1 low)'
check broken 2 2 "error: unexpected argument '--config' found"
check broken 2 1 'error: failed to fetch advisory database'
grep -q '^::error title=audit::exit 1 without a verdict' "$tmp/log" || { echo "FAIL: no annotation" >&2; exit 1; }
check broken 2 127 'cargo: command not found'
echo "audit.sh: ok"
