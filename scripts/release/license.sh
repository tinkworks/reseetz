#!/usr/bin/env bash
# The project's license, read from root Cargo.toml's `[workspace.package] license`: the one place
# it is chosen (scripts/template/init.py --license switches it). Release metadata reads it here so
# the image labels and the Homebrew formula can't drift from the crates.
#
#   license.sh          the SPDX expression, e.g. "MIT OR Apache-2.0"
#   license.sh --brew   the Homebrew formula's license line
set -euo pipefail
manifest="$(dirname "$0")/../../Cargo.toml"
spdx=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$manifest" | head -n 1)
[[ -n "$spdx" ]] || { echo "license.sh: no license = \"…\" in $manifest" >&2; exit 1; }
case "${1:-}" in
  "") printf '%s\n' "$spdx" ;;
  --brew)
    if [[ "$spdx" == *" OR "* ]]; then
      # "MIT OR Apache-2.0" -> license any_of: ["MIT", "Apache-2.0"]
      printf 'license any_of: ["%s"]\n' "${spdx// OR /\", \"}"
    else
      printf 'license "%s"\n' "$spdx"
    fi ;;
  *) echo "usage: license.sh [--brew]" >&2; exit 2 ;;
esac
