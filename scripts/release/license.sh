#!/usr/bin/env bash
# The project's license, read from root Cargo.toml's `[workspace.package] license`: the one place
# it is chosen (scripts/template/init.py --license switches it). The image labels read it here, so
# they can't drift from the crates; `release-plan brew` reads the same line for the Homebrew formula.
#
#   license.sh          the SPDX expression, e.g. "MIT OR Apache-2.0"
set -euo pipefail
manifest="$(dirname "$0")/../../Cargo.toml"
spdx=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$manifest" | head -n 1)
[[ -n "$spdx" ]] || { echo "license.sh: no license = \"…\" in $manifest" >&2; exit 1; }
printf '%s\n' "$spdx"
