#!/usr/bin/env bash
# Installs the pinned actionlint (ci/tools.txt) from its release, checked against ci/tools.sha256.
# The PyPI wheel it replaces is built on the spot, which takes seconds.
#
#   scripts/ci/actionlint.sh [directory]     default ~/.local/bin
set -euo pipefail

dir=${1:-$HOME/.local/bin}
cd "$(dirname "$0")/../.."
version=$(scripts/ci/tools.sh version actionlint)
if [[ "$("$dir/actionlint" -version 2>/dev/null | head -1)" == "$version" ]]; then
  echo "actionlint $version"
  exit 0
fi

case "$(uname -m)" in
  x86_64) arch=amd64 ;;
  aarch64 | arm64) arch=arm64 ;;
  *) echo "actionlint.sh: no pinned build for $(uname -m)" >&2; exit 1 ;;
esac
name="actionlint_${version}_$(uname -s | tr '[:upper:]' '[:lower:]')_$arch.tar.gz"
want=$(awk -v n="$name" '$2 == n { print $1 }' ci/tools.sha256)
[[ -n "$want" ]] || { echo "actionlint.sh: no SHA-256 for $name in ci/tools.sha256" >&2; exit 1; }

# Left in the temporary directory, which the system empties.
archive=$(mktemp)
curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$archive" \
  "https://github.com/rhysd/actionlint/releases/download/v$version/$name"
echo "$want  $archive" | shasum -a 256 --check --quiet
mkdir -p "$dir"
tar -xzf "$archive" -C "$dir" actionlint
echo "actionlint $version"
