#!/usr/bin/env bash
# Creates the release workflow's environments, instead of clicking through Settings: `release`
# and `crates-io`, each deployable only from branch `main` and tags `v*`. Safe to rerun: an
# environment that already has custom deployment rules isn't PUT again, and one that doesn't keeps
# its reviewers and wait timer (the PUT replaces every protection rule it's given).
#
#   scripts/release/setup-github.sh [owner/repo]
#
# Needs gh with admin on the repository. The HOMEBREW_TAP_TOKEN secret is still added by hand
# (README "Releases"), since this script never handles a secret.
set -euo pipefail
repo=${1:-${GITHUB_REPOSITORY:-$(gh repo view --json nameWithOwner --jq .nameWithOwner)}}

for env in release crates-io; do
  # The current rules as a PUT body, or nothing for a missing environment.
  body=$(gh api "repos/$repo/environments/$env" --jq '
    if .deployment_branch_policy.custom_branch_policies then "custom" else
    ([.protection_rules[]? | select(.type == "required_reviewers")][0]) as $r
    | {wait_timer: ([.protection_rules[]? | select(.type == "wait_timer") | .wait_timer][0] // 0),
       deployment_branch_policy: {protected_branches: false, custom_branch_policies: true}}
    + (if $r then {prevent_self_review: ($r.prevent_self_review // false),
                   reviewers: [$r.reviewers[] | {type, id: .reviewer.id}]} else {} end)
    end' 2>/dev/null) || body='{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
  if [[ "$body" != custom ]]; then
    gh api -X PUT "repos/$repo/environments/$env" --silent --input - <<<"$body"
  fi
  have=$(gh api "repos/$repo/environments/$env/deployment-branch-policies" \
    --jq '.branch_policies[] | "\(.type // "branch") \(.name)"')
  for want in "branch main" "tag v*"; do
    if grep -qxF -- "$want" <<<"$have"; then continue; fi
    gh api -X POST "repos/$repo/environments/$env/deployment-branch-policies" --silent \
      -f "type=${want%% *}" -f "name=${want#* }"
  done
  echo "$env: $(gh api "repos/$repo/environments/$env/deployment-branch-policies" \
    --jq '[.branch_policies[] | "\(.type // "branch") \(.name)"] | join(", ")')"
done
