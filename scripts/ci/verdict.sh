#!/usr/bin/env bash
# CI's change plan and Kani crate list, from ci-verdict.toml. In CI the tinkworks/ci-verdict
# action puts ci-verdict on PATH; locally scripts/ci/pinned-binary.sh downloads the pinned one.
#
#   scripts/ci/verdict.sh plan [--check NAME]...   # the event's plan: a PR diffs HEAD^1..HEAD (the
#                                                   # merge commit's base), any other event runs all
#   scripts/ci/verdict.sh kani                     # `kani=<crates>` for the event (empty on a PR)
#
# Env: EVENT (github.event_name); CI_VERDICT_BIN overrides the binary, for tests.
set -euo pipefail
cd "$(dirname "$0")/../.."
bin=${CI_VERDICT_BIN:-}
if [[ -z "$bin" ]]; then
  if command -v ci-verdict >/dev/null 2>&1; then
    bin=$(command -v ci-verdict)
  else
    bin=$(scripts/ci/pinned-binary.sh tinkworks/ci-verdict)
  fi
fi
event=${EVENT:-}
case "${1:-}" in
  plan)
    shift
    if [[ "$event" == pull_request ]]; then
      "$bin" plan --base HEAD^1 "$@"
    else
      "$bin" plan --all "$@"
    fi
    ;;
  kani)
    shift
    # A pull request and the merge queue run no Kani; a dispatch runs every harness; a push
    # classifies its diff. The base is only read when the event needs a diff.
    if [[ "$event" == *_dispatch ]]; then
      "$bin" kani --event "$event" --all
    else
      "$bin" kani --event "$event" --base HEAD^1
    fi
    ;;
  *)
    echo "usage: scripts/ci/verdict.sh (plan [--check NAME]... | kani)" >&2
    exit 2
    ;;
esac
