#!/usr/bin/env bash
# plan.sh: what this release.yml run does, as key=value lines for $GITHUB_OUTPUT. The pinned
# release-plan (scripts/ci/pinned-binary.sh, https://github.com/tinkworks/release-plan) decides `mode`
# and prints why, version, tag and prerelease. This says which event it was and adds what follows
# from the mode: label, sha, epoch, publish, retention.
# Env: EVENT, REF_TYPE, REF_NAME (github.*), BEFORE (push only: the commit main was at before the
# push), HEAD_REF (pull_request only: the PR's branch; the checkout is its merge commit). Needs the
# whole history and every tag.
# Fails, with no mode, when release-plan can't decide: it never guesses a missing fact.
set -euo pipefail
cd "$(dirname "$0")/../.."
plan=$(scripts/ci/pinned-binary.sh tinkworks/release-plan) || {
  echo "::error::plan.sh: couldn't get release-plan; if the download failed, rerun the job" >&2
  exit 1
}
err=$(mktemp)
trap 'rm -f "$err"' EXIT
# ask ARG...: release-plan, with the reason for a failure on the run's page too.
ask() {
  local rc=0
  "$plan" "$@" 2>"$err" || rc=$?
  if ((rc)); then sed 's/^/::error::/' "$err" >&2; else cat "$err" >&2; fi
  return "$rc"
}

# The internal pins, and the manifests below, have the workspace version.
manifests=()
rc=0
ask check ${manifests[@]+"${manifests[@]}"} >&2 || rc=$?
((rc != 1)) || echo "::error::can't release: run scripts/release/set-version.sh to make the versions agree" >&2
((rc == 0)) || exit "$rc"

case "${EVENT:-}/${REF_TYPE:-}" in
  push/tag) event=(tag "$REF_NAME") ;;
  # --untagged: release any version without a tag, including the first release at the initial workspace version
  # (a push cannot raise it) and a release retried by the next push after a failure before the tag. Needs every tag;
  # the jobs that run this fetch-depth 0.
  push/branch) event=(push --before "$BEFORE" --untagged) ;;
  # HEAD^1 is the main GitHub merged the PR into. The event's base.sha can be older, and then other
  # people's changes count as the PR's. The build paths are the files that decide how a release is
  # built; one that no longer exists is an error. --untagged matches the push policy above, so a release
  # PR for a version that was already on main still rehearses as a release.
  pull_request/*)
    event=(pr --branch "$HEAD_REF" --base "HEAD^1" --untagged
      --build-path .github/workflows/release.yml
      --build-path scripts/release/
      --build-path ci/Dockerfile
      --build-path .dockerignore)
    ;;
  workflow_dispatch/*) event=(manual) ;;
  *) echo "::error::plan.sh: no rule for EVENT=${EVENT:-} REF_TYPE=${REF_TYPE:-}" >&2; exit 2 ;;
esac
decision=$(ask "${event[@]}")

field() { sed -n "s/^$1=//p" <<<"$decision"; }
version=$(field version)
if [[ "$version" == *+* ]]; then
  echo "::error::can't release $version: an image tag can't hold a +" >&2
  exit 2
fi
sha=$(git rev-parse HEAD)
if [[ "$(field mode)" == release ]]; then
  publish=true label=$version retention=7
else
  publish=false label="$version-dev.$(date -u +%Y%m%d).${sha:0:7}" retention=14
fi
cat <<OUT
$decision
label=$label
sha=$sha
epoch=$(git log -1 --format=%ct)
publish=$publish
retention=$retention
OUT
