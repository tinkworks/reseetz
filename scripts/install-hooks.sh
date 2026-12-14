#!/usr/bin/env bash
# Point git at the committed hooks in .githooks/ (pre-push: scripts/prepush.sh).
# Undo with `git config --unset core.hooksPath`; skip once with `git push --no-verify`.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
git config core.hooksPath .githooks
echo "hooks: core.hooksPath = .githooks (pre-push runs scripts/prepush.sh)"
