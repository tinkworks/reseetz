#!/usr/bin/env bash
# notes.sh <tag> [<commit>]: release notes = CHANGELOG section (if any) + commits since the
# previous tag + install/verify instructions. <commit> defaults to <tag>; the release job passes
# the commit, since a release PR's tag only exists once the release is published. reseetz
# pushes straight to main, so `git log` is the change list (GitHub's --generate-notes would list
# almost nothing but Dependabot PRs).
set -euo pipefail
tag="$1" version="${1#v}" rev="${2:-$1}" repo="${GITHUB_REPOSITORY:-tinkworks/reseetz}"
prev="$(git describe --tags --abbrev=0 --match 'v*' "${rev}^" 2>/dev/null || true)"
url="https://github.com/${repo}/releases/download/${tag}"
section="$(bash "$(dirname "${BASH_SOURCE[0]}")/changelog.sh" section "$version")"
[[ -n "$section" ]] && printf '%s\n\n' "$section"
echo "## Changes${prev:+ since $prev}"
echo
git log --no-merges --format='- %s (%h)' "${prev:+$prev..}$rev"
cat <<NOTES

## Install

\`\`\`sh
brew install tinkworks/tap/reseetz                     # macOS / Linux (stable releases)
docker pull ghcr.io/${repo}:${version}
curl -LO ${url}/reseetz-${version}-x86_64-unknown-linux-gnu.tar.gz   # or -musl, aarch64-*, *-apple-darwin, .zip on Windows
\`\`\`

## Verify

\`\`\`sh
curl -LO ${url}/SHA256SUMS && sha256sum -c --ignore-missing SHA256SUMS
gh attestation verify reseetz-${version}-x86_64-unknown-linux-gnu.tar.gz -R ${repo}
gh attestation verify oci://ghcr.io/${repo}:${version} -R ${repo}
\`\`\`

The desktop app (\`reseetz-desktop-*\`) is ad-hoc signed on macOS: after unzipping, run
\`xattr -dr com.apple.quarantine reseetz.app\`. On Linux it needs \`libxkbcommon-x11-0\`,
\`libwayland-client0\` and a Vulkan driver. musl builds are static but use musl's slower allocator;
prefer the gnu builds for \`loadgen\` and \`serve\` under load.
NOTES
