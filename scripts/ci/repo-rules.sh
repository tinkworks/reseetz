#!/usr/bin/env bash
# Checks repo-rules.toml with the pinned repo-rules binary (scripts/ci/pinned-binary.sh). Compiles
# nothing.
#
#   scripts/ci/repo-rules.sh [base]     base: the commit a ratchet compares with (default: HEAD^1)
#
# REPO_RULES_DIR keeps the binary somewhere else, so copies of this repository can share it.
#
# The default suits CI (fetch-depth: 2): a pull request's merge commit against main, or a push
# against the commit before it. Locally, pass `origin/main`.
#
# Nothing else checks most of these rules, so a download that fails after its retries fails the job,
# like a wrong SHA-256, a broken rule and a rule that can't be checked. Rerun it.
set -euo pipefail
cd "$(dirname "$0")/../.."

bin=$(PINNED_DIR=${REPO_RULES_DIR:-} scripts/ci/pinned-binary.sh tinkworks/repo-rules) || {
  rc=$?
  [[ $rc == 3 ]] || exit "$rc"
  echo "::error title=repo-rules didn't run::could not download it, so no rule was checked: rerun this job"
  exit 1
}

base=${1:-HEAD^1}
# A repository's first commit has nothing before it: compare it with itself. A shallow clone still
# lists the parent it didn't fetch, so there `HEAD^1` stays and fails.
head=$(git cat-file -p HEAD)
if [[ $# -eq 0 && "${head%%$'\n\n'*}" != *$'\nparent '* ]]; then base=HEAD; fi
"$bin" check --base "$base"
