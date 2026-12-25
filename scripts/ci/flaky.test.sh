#!/usr/bin/env bash
# flaky.sh against a nextest-shaped JUnit report.
set -euo pipefail
here=$(dirname "$0")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat >"$tmp/junit.xml" <<'XML'
<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="3" failures="0" errors="0">
    <testsuite name="reseetz::e2e" tests="3" disabled="0" errors="0" failures="0">
        <testcase name="steady" classname="reseetz::e2e" timestamp="t" time="0.1">
        </testcase>
        <testcase name="sometimes" classname="reseetz::e2e" timestamp="t" time="0.2">
            <flakyFailure timestamp="t" time="0.1" type="test failure">boom</flakyFailure>
        </testcase>
        <testcase name="fine" classname="reseetz-core" timestamp="t" time="0.1"/>
    </testsuite>
</testsuites>
XML
out=$(GITHUB_STEP_SUMMARY="$tmp/summary" "$here/flaky.sh" "$tmp/junit.xml")
grep -qx '::warning title=flaky test::reseetz::e2e sometimes passed only on retry' <<<"$out" || { echo "FAIL: $out" >&2; exit 1; }
grep -q '1 flaky test' "$tmp/summary" || { echo "FAIL: summary" >&2; exit 1; }
if GITHUB_STEP_SUMMARY=/dev/null FLAKY_FAIL=1 "$here/flaky.sh" "$tmp/junit.xml" >/dev/null; then echo "FAIL: FLAKY_FAIL" >&2; exit 1; fi
grep -v flakyFailure "$tmp/junit.xml" >"$tmp/clean.xml"
[[ "$("$here/flaky.sh" "$tmp/clean.xml")" == "no flaky tests" ]] || { echo "FAIL: clean report" >&2; exit 1; }
echo "flaky.sh: ok"
