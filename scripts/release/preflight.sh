#!/usr/bin/env bash
# One-time release setup, checked before anything builds: a release that would fail in its last
# job (after every build) fails in the first, saying what to do. The release workflow's `verify`
# job runs it as `error` for a release and `warning` for a dry run (the release PR), so a missing
# step shows before the merge.
#
#   scripts/release/preflight.sh error|warning
#
# Checks: every publishable crate already has a version on crates.io (trusted publishing can't
# create a crate; this one is an error). And the `release` environment (plus `crates-io`, when a
# crate is publishable) exists: only ever a warning, since GitHub creates a missing environment
# when a job first uses it, just without the deployment rules that keep it to `main` and `v*`.
# Secrets can't be read with the workflow token, so HOMEBREW_TAP_TOKEN isn't checked.
# Env: GITHUB_REPOSITORY (owner/name), GH_TOKEN.
set -euo pipefail

level=${1:-}
[[ "$level" == error || "$level" == warning ]] || { echo "usage: preflight.sh error|warning" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
plan=$(command -v release-plan || "$here/../ci/pinned-binary.sh" tinkworks/release-plan)
repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}
problems=()

publishable=$("$plan" publish list)
unpublished=$("$plan" publish unpublished)
if [[ -n "$unpublished" ]]; then
  problems+=("crates never published: $(tr '\n' ' ' <<<"$unpublished")- publish them once with a token (scripts/release/first-publish.sh, README \"First release\"), add each one's trusted publisher, then re-run")
fi

envs=(release)
[[ -z "$publishable" ]] || envs+=(crates-io)
for e in "${envs[@]}"; do
  if ! err=$(gh api "repos/$repo/environments/$e" --silent 2>&1); then
    if [[ "$err" == *"HTTP 404"* ]]; then
      echo "::warning::environment '$e' is missing; GitHub will create it with no deployment rules: run scripts/release/setup-github.sh (README \"First release\")"
    else
      echo "::warning::could not check environment '$e': $err"
    fi
  fi
done

for p in "${problems[@]}"; do echo "::$level::$p"; done
if ((${#problems[@]})); then
  [[ "$level" == error ]] && exit 1
else
  echo "release setup: ok (${envs[*]}${publishable:+; every publishable crate is on crates.io})"
fi
exit 0
