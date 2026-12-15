#!/usr/bin/env bash
# Runs the pinned ci-setup binary (version in ci/tools.txt, sums in ci/tools.sha256), leaving the
# caller's working directory alone: ci-setup's subcommands act on it. Compiles nothing.
#
#   scripts/ci/ci-setup.sh <subcommand> [args...]
#
# A ci-setup already on PATH at the pinned version (the action puts one there) is used as it is;
# otherwise the binary is downloaded once into target/tools (scripts/ci/pinned-binary.sh).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
version=$("$root/scripts/ci/tools.sh" version ci-setup)
if command -v ci-setup >/dev/null && [[ "$(ci-setup --version 2>/dev/null || true)" == "ci-setup $version" ]]; then
  exec ci-setup "$@"
fi
bin=$(cd "$root" && scripts/ci/pinned-binary.sh tinkworks/ci-setup)
exec "$bin" "$@"
