#!/usr/bin/env bash
# Surfaces tests that failed and then passed on retry (nextest JUnit: a <testcase> holding
# <flakyFailure>). CI's profile does not retry (docs/timing-tests.md); should a retry ever be
# configured, this keeps it visible: a warning annotation per flaky test and a list in the job summary.
#
#   scripts/ci/flaky.sh [junit.xml]     (default: target/nextest/ci/junit.xml)
#
# Exit 0 either way; set FLAKY_FAIL=1 to fail when any test is flaky.
set -euo pipefail

junit=${1:-target/nextest/ci/junit.xml}
[[ -f "$junit" ]] || { echo "flaky.sh: no $junit"; exit 0; }

# One line per flaky test: "classname name". JUnit from nextest puts each testcase on its own
# element; the flakyFailure children follow it.
flaky=$(awk '
  /<testcase / {
    match($0, /name="[^"]*"/); name = substr($0, RSTART + 6, RLENGTH - 7)
    match($0, /classname="[^"]*"/); cls = substr($0, RSTART + 11, RLENGTH - 12)
  }
  /<flakyFailure/ && name != "" { print cls " " name; name = "" }
  /<\/testcase>/ { name = "" }
' "$junit" | sort -u)

if [[ -z "$flaky" ]]; then
  echo "no flaky tests"
  exit 0
fi

n=$(grep -c . <<<"$flaky")
{
  echo "## $n flaky test(s): passed only on retry"
  echo
  while read -r cls name; do echo "- \`$cls\` \`$name\`"; done <<<"$flaky"
  echo
  echo "Fix the test (docs/development.md#tests-on-a-loaded-host) or open an issue for it."
} >>"${GITHUB_STEP_SUMMARY:-/dev/stdout}"
while read -r cls name; do echo "::warning title=flaky test::$cls $name passed only on retry"; done <<<"$flaky"
[[ "${FLAKY_FAIL:-0}" != 1 ]]
