#!/usr/bin/env bash
# PR CI's side of pre-push attestations (docs/attest.md): find the gate's attestation for the PR
# head and verify it. Two phases, so the job only installs Rust when there is something to verify:
#
#   scripts/ci/attest.sh fetch    eligibility + the attestation; prints verify=true|false
#   scripts/ci/attest.sh verify   reseetz-attest verify against the base's allowlist and the gate's plan
#
# Env: REPO, HEAD_SHA, BASE_SHA, HEAD_REF, GH_TOKEN; ATTEST_DIR (scratch; default $RUNNER_TEMP);
# GITHUB_STEP_SUMMARY when set. The checkout must hold both commits (fetch-depth: 0).
# Exit: 0 verified, not attested or not eligible (the summary says which); 1 rejected.
set -euo pipefail

# Why the PR can't use an attestation, or nothing: head ref $1, changed paths on stdin.
ineligible() {
  local ref="$1" path
  if [[ "$ref" == release/* ]]; then
    echo "a release PR runs full CI"
    return 0
  fi
  while IFS= read -r path; do
    case "$path" in
      # What decides what a green means: workflows, CI policy and tool pins, the signer
      # allowlist, the verifier and the gate's plan.
      .github/* | ci/* | deny.toml | crates/reseetz-attest/* | scripts/ci/* | scripts/prepush.sh)
        echo "it changes $path (workflow or CI policy)"
        return 0 ;;
      # What decides how the verifier builds and runs, since it is built from the PR's checkout: a
      # `[patch]`, an alias, a target runner or a toolchain path could replace it.
      Cargo.toml | Cargo.lock | .cargo/* | rust-toolchain | rust-toolchain.toml)
        echo "it changes $path (how the verifier is built)"
        return 0 ;;
    esac
  done
  return 0
}

note() {
  echo "attest: $*" >&2
  printf '## attest\n\n%s\n' "$*" >>"${GITHUB_STEP_SUMMARY:-/dev/stderr}"
}

fetch() {
  local why commit paths
  # --no-renames: a rename is listed at its old path too, so moving a file away from a listed path
  # still counts. quotePath: a name with non-ASCII letters comes out as it is, not in quotes.
  # Capture the diff before filtering: `ineligible` returns at once for a release/* ref without
  # reading stdin, and a pipe under pipefail then fails the job with git's SIGPIPE (141).
  paths="$(git -c core.quotePath=false diff --name-only --no-renames "$BASE_SHA...$HEAD_SHA")"
  why="$(ineligible "$HEAD_REF" <<<"$paths")"
  if [[ -n "$why" ]]; then
    note "Not eligible: $why."
    echo "verify=false"
    return 0
  fi
  if ! commit="$(gh api "repos/$REPO/git/ref/attest/$HEAD_SHA" --jq .object.sha 2>/dev/null)"; then
    note "Not attested: no refs/attest/${HEAD_SHA:0:12} (the gate signs with \`scripts/prepush.sh --attest\`)."
    echo "verify=false"
    return 0
  fi
  gh api -H "Accept: application/vnd.github.raw" "repos/$REPO/contents/attestation?ref=$commit" >"$ATTEST_DIR/attestation"
  echo "verify=true"
}

verify() {
  local required out rc=0
  # The allowlist comes from the base, so a PR can't add its own key.
  if ! git show "$BASE_SHA:ci/attest-signers.txt" >"$ATTEST_DIR/signers" 2>/dev/null; then
    note "Rejected: the base has no ci/attest-signers.txt."
    return 1
  fi
  # What the gate must have run: its own plan for this PR's change.
  required="$(PREPUSH_BASE="$BASE_SHA" scripts/prepush.sh --plan | paste -sd, -)"
  out="$(cargo run --locked -q -p reseetz-attest --profile ci -- verify --commit "$HEAD_SHA" \
    --signers "$ATTEST_DIR/signers" --require "$required" --attestation "$ATTEST_DIR/attestation")" || rc=$?
  case "$rc" in
    0) note "Verified ${HEAD_SHA:0:12}: ${out#verified: }. Required: ${required:-nothing}." ;;
    1) note "Rejected ${HEAD_SHA:0:12}: ${out#rejected: }."; return 1 ;;
    *) note "The verifier failed (exit $rc)."; return "$rc" ;;
  esac
}

main() {
  ATTEST_DIR=${ATTEST_DIR:-${RUNNER_TEMP:?ATTEST_DIR or RUNNER_TEMP}}
  case "${1:-}" in
    fetch) fetch ;;
    verify) verify ;;
    *) echo "usage: scripts/ci/attest.sh fetch|verify" >&2; return 2 ;;
  esac
}

# Sourced by attest.test.sh for its functions; run directly, it does the phase.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
