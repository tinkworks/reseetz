#!/usr/bin/env bash
# Does a pull request that changes shipped code say what changed for users? It passes when it adds
# a changelog.d/ fragment (scripts/release/changelog.sh), touches CHANGELOG.md (a release PR), has
# the `no-changelog` label, or its body has a line `No changelog: <reason>`. Asking here, while the
# author has the context, beats reconstructing entries from PR titles at release time.
#
#   git diff --name-only --no-renames BASE HEAD | scripts/ci/fragment.sh
# Run it at the root of the checkout: a fragment the pull request deleted or moved away doesn't count.
# Env: LABELS (comma-separated), PR_BODY, AUTHOR (Dependabot's bumps are exempt).
set -euo pipefail

# Code a user runs. Tests, docs, CI and scripts don't need an entry.
shipped() {
  case "$1" in
    */tests/* | */benches/* | crates/reseetz-testkit/*) return 1 ;;
    web/test/* | web/e2e/*) return 1 ;; # strip:web
    crates/* | apps/*) return 0 ;;
    desktop/src/*) return 0 ;; # strip:desktop
    web/src/*) return 0 ;; # strip:web
    *) return 1 ;;
  esac
}

needs=() has=false
while IFS= read -r path; do
  [[ -n "$path" ]] || continue
  case "$path" in
    changelog.d/README.md) ;;
    changelog.d/*.md | CHANGELOG.md) if [[ -e "$path" ]]; then has=true; fi ;;
  esac
  if shipped "$path"; then needs+=("$path"); fi
done

if [[ ${#needs[@]} -eq 0 ]]; then echo "changelog: no shipped code changed"; exit 0; fi
if [[ "$has" == true ]]; then echo "changelog: fragment present"; exit 0; fi
if [[ ",${LABELS:-}," == *,no-changelog,* ]]; then echo "changelog: labeled no-changelog"; exit 0; fi
if [[ "${AUTHOR:-}" == "dependabot[bot]" ]]; then echo "changelog: Dependabot bump"; exit 0; fi
body=$(tr -d '\r' <<<"${PR_BODY:-}")
if grep -qiE '^no changelog: *[^ ]' <<<"$body"; then
  echo "changelog: the PR body says why there is no entry"; exit 0
fi
{
  echo "changelog: this PR changes shipped code but adds no changelog.d/ fragment:"
  printf '  %s\n' "${needs[@]:0:5}"
  [[ ${#needs[@]} -le 5 ]] || echo "  ... and $((${#needs[@]} - 5)) more"
  echo "Add changelog.d/<slug>.<added|changed|deprecated|removed|fixed|security>.md with '- ' bullets,"
  echo "or, if users can't notice the change, label the PR no-changelog or add a body line"
  echo "'No changelog: <reason>'."
} >&2
exit 1
