#!/usr/bin/env bash
# Unit tests for strip.py (scripts/lint.sh `scripts`); strip-check.sh strips real copies.
set -euo pipefail
if ! out=$(python3 "$(dirname "$0")/strip_test.py" 2>&1); then
  echo "$out" >&2
  exit 1
fi
echo "strip.py: ok"
