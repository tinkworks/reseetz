#!/usr/bin/env bash
# Open the release PR. Usage: scripts/release/release.sh X.Y.Z[-pre]
# Branches release/vX.Y.Z from origin/main, sets the version (set-version.sh), refreshes both
# lockfiles without upgrading anything, folds the changelog.d/ fragments and any CHANGELOG.md
# `## [Unreleased]` entries into `## [X.Y.Z] - today` (changelog.sh cut, which deletes the
# fragments), commits, pushes and opens a PR whose body is that changelog section.
# The PR runs release.yml as a dry run (every target built, packaged and smoke-tested); merge it
# once that passes. Merging the PR starts .github/workflows/release.yml, which tags vX.Y.Z only
# once the release is published. (bump.sh is the manual path: commit and tag locally, push both.)
# Env: CARGO, GH (stand-ins for tests), RELEASE_DATE (default: today, UTC).
set -euo pipefail
new="${1:?usage: release.sh X.Y.Z[-pre]}"
[[ "$new" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?$ ]] || { echo "version must be X.Y.Z[-pre]" >&2; exit 2; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cargo="${CARGO:-cargo}" gh="${GH:-gh}"
tag="v$new" branch="release/v$new"

[[ -z "$(git status --porcelain)" ]] || { echo "working tree is not clean" >&2; exit 1; }
git fetch -q origin main --tags
if git rev-parse -q --verify "refs/tags/$tag" >/dev/null || [[ -n "$(git ls-remote --tags origin "refs/tags/$tag")" ]]; then
  echo "$tag exists (tags are immutable)" >&2; exit 1
fi
if [[ -n "$(git ls-remote --heads origin "refs/heads/$branch")" ]]; then
  echo "$branch is already on origin: is its PR open?" >&2; exit 1
fi

git switch -q -c "$branch" origin/main
bash "$here/set-version.sh" "$new"
# Refresh the lockfiles (workspace and path-crate versions) without upgrading anything.
"$cargo" update --workspace --offline
[[ -f desktop/Cargo.toml ]] && (cd desktop && "$cargo" metadata --format-version 1 >/dev/null) # strip:desktop
bash "$here/changelog.sh" cut "$new" "${RELEASE_DATE:-$(date -u +%F)}"

body="$(mktemp)"; trap 'rm -f "$body"' EXIT
bash "$here/changelog.sh" section "$new" > "$body"
printf "\n---\n\nMerge once the Release workflow's dry run on this PR passes: merging publishes %s.\n" "$tag" >> "$body"
git commit -qam "Release $tag"
git push -q -u origin "$branch"
"$gh" pr create --base main --head "$branch" --title "Release $tag" --body-file "$body"
