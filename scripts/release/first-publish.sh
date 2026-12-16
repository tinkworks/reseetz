#!/usr/bin/env bash
# The first crates.io publish, by hand: trusted publishing (the release workflow's `crates-io` job)
# can't create a crate, so each crate's first version goes up with a personal token once.
#
#   scripts/release/first-publish.sh
#
# Lists the crates crates.io has never seen and publishes those only (a new version of a crate that
# is already there waits for the release; rerun this after a rate limit: published crates drop off
# the list), then prints each crate's trusted-publisher page and
# the values to enter. Afterwards revoke the token, then merge the release PR.
#
# The token: a crates.io API token with the publish-new scope, in CARGO_REGISTRY_TOKEN or from
# `cargo login < token-file` (pasting it into `cargo login` leaves it in the scrollback). A token
# left in ~/.cargo/credentials.toml by another project fails with "403 authentication failed".
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
plan=$(command -v release-plan || "$here/../ci/pinned-binary.sh" tinkworks/release-plan)
repo=${GITHUB_REPOSITORY:-$(gh repo view --json nameWithOwner --jq .nameWithOwner 2>/dev/null || echo OWNER/REPO)}

new=$("$plan" publish unpublished)
if [[ -z "$new" ]]; then
  echo "Every publishable crate is already on crates.io."
else
  n=$(wc -l <<<"$new" | tr -d ' ')
  echo "Never published ($n): $(tr '\n' ' ' <<<"$new")"
  if ((n > 5)); then
    echo "crates.io allows 5 new crates at once, then about 1 every 10 minutes. On a 429, wait"
    echo "until the time it names and run this again: published crates are skipped."
  fi
  log=$(mktemp)
  trap 'rm -f "$log"' EXIT
  args=()
  while read -r c; do args+=(-p "$c"); done <<<"$new"
  if ! "${CARGO:-cargo}" publish --locked "${args[@]}" 2>&1 | tee "$log"; then
    if grep -q '429' "$log"; then
      echo
      echo "Rate limited: $(grep -oE 'try again after [^.]*GMT' "$log" | head -1). Run this again then."
    fi
    exit 1
  fi
fi

echo
echo "Now add a trusted publisher for each crate (crates.io → the crate → Settings → Trusted Publishing):"
echo "  Repository owner: ${repo%%/*}   Repository name: ${repo#*/}"
echo "  Workflow filename: release.yml  Environment: crates-io"
"$plan" publish list | while read -r name _; do
  echo "  https://crates.io/crates/$name/settings/new-trusted-publisher"
done
echo "Then revoke the token, and merge the release PR."
