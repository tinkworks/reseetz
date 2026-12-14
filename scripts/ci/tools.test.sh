#!/usr/bin/env bash
# tools.sh install-missing with a fake `shellcheck`: left out only at the pinned version.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
no() { echo "FAIL: $*" >&2; exit 1; }
pin=$("$here/tools.sh" version shellcheck)
typos=$("$here/tools.sh" install-action typos)
# The host's own shellcheck must not count.
export PATH="$tmp:$PATH"
fake() { printf '#!/bin/sh\n%s\n' "$1" >"$tmp/shellcheck"; chmod +x "$tmp/shellcheck"; }
check() {
  local got
  got=$("$here/tools.sh" install-missing shellcheck typos)
  [[ "$got" == "$1" ]] || no "$2: $got"
}
fake "echo 'version: $pin'"
check "$typos" "pinned version present"
fake "echo 'version: 0.0.1'"
check "shellcheck@$pin,$typos" "another version present"
fake "exit 127"
check "shellcheck@$pin,$typos" "no shellcheck"
echo "tools.sh: ok"
