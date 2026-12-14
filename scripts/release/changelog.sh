#!/usr/bin/env bash
# CHANGELOG.md (Keep a Changelog) and its fragments in changelog.d/, in the current directory.
#   changelog.sh check                        every fragment is named and written as below
#   changelog.sh cut X.Y.Z[-pre] YYYY-MM-DD   fold the fragments into `## [Unreleased]`, move those
#                                             entries under a new `## [X.Y.Z] - date`, delete the
#                                             fragments and leave Unreleased empty
#   changelog.sh section X.Y.Z[-pre]          print that version's entries (empty if none)
#
# A fragment is changelog.d/<slug>.<kind>.md, kind one of added, changed, deprecated, removed,
# fixed, security: one or more `- ` bullets, continuation lines indented. One file per change, so
# two PRs never edit the same lines (a single Unreleased list conflicted on almost every other PR).
set -euo pipefail
cmd="${1:?usage: changelog.sh check | cut VERSION DATE | section VERSION}"
file=CHANGELOG.md dir=changelog.d
kinds=(added changed deprecated removed fixed security)

section() {
  [[ -f "$file" ]] || return 0
  # Leading and trailing blank lines dropped.
  awk -v v="$1" '
    index($0, "## [" v "]") == 1 {f=1; next}
    /^## \[/ {f=0}
    !f {next}
    /^[[:space:]]*$/ {if (seen) blank++; next}
    {while (blank > 0) {print ""; blank--} print; seen=1}' "$file"
}

# The fragment files, sorted; README.md (the directory's own note) is not one.
fragments() {
  [[ -d "$dir" ]] || return 0
  find "$dir" -maxdepth 1 -type f -name '*.md' ! -name README.md | LC_ALL=C sort
}

check() {
  local f base kind bad=0
  while IFS= read -r f; do
    base="${f##*/}" kind="${f%.md}" kind="${kind##*.}"
    if [[ "$base" != ?*.*.md ]] || [[ " ${kinds[*]} " != *" $kind "* ]]; then
      echo "$f: name it <slug>.<kind>.md, kind one of: ${kinds[*]}" >&2; bad=1; continue
    fi
    # The first non-blank line is a bullet; every other non-blank line is a bullet or indented.
    awk 'NF && !seen && !/^- / {exit 1} NF {seen=1} NF && !/^- / && !/^ / {exit 1} END {exit !seen}' "$f" \
      || { echo "$f: write '- ' bullets (continuation lines indented), nothing else" >&2; bad=1; }
  done < <(fragments)
  if [[ -d "$dir" ]]; then
    while IFS= read -r f; do
      echo "$f: only changelog.d/<slug>.<kind>.md files belong here" >&2; bad=1
    done < <(find "$dir" -mindepth 1 -maxdepth 1 \( ! -name '*.md' -o -type d \))
  fi
  return "$bad"
}

# Unreleased's entries by kind (its own, then each fragment's), as the section's new body.
assembled() {
  local body k title f
  body="$(section Unreleased)"
  # Each entry must sit under a heading this knows, or folding the fragments in would drop it.
  # (The headings through the environment: macOS's awk refuses a newline in an -v value.)
  printf '%s\n' "$body" | OK="$(printf '### %s\n' Added Changed Deprecated Removed Fixed Security)" awk '
    BEGIN {n = split(ENVIRON["OK"], h, "\n"); for (i = 1; i <= n; i++) known[h[i]] = 1}
    /^### / {if (!($0 in known)) {print "unknown heading under Unreleased: " $0 > "/dev/stderr"; bad=1} in_h=1; next}
    NF && !in_h {print "an Unreleased entry is not under a ### heading: " $0 > "/dev/stderr"; bad=1}
    END {exit bad}' || return 1
  for k in "${kinds[@]}"; do
    # Capitalized without ${k^}, which macOS's bash 3.2 lacks.
    title="$(printf '%s' "${k:0:1}" | tr '[:lower:]' '[:upper:]')${k:1}"
    {
      printf '%s\n' "$body" | awk -v t="### $title" '$0 == t {f=1; next} /^### / {f=0} f && NF'
      while IFS= read -r f; do
        if [[ "$f" == *."$k".md ]]; then awk 'NF' "$f"; fi
      done < <(fragments)
    } > "$tmp"
    if [[ -s "$tmp" ]]; then printf '### %s\n\n%s\n\n' "$title" "$(cat "$tmp")"; fi
  done
}

case "$cmd" in
  check) check ;;
  section) section "${2:?usage: changelog.sh section VERSION}" ;;
  cut)
    version="${2:?usage: changelog.sh cut VERSION DATE}" date="${3:?usage: changelog.sh cut VERSION DATE}"
    [[ -f "$file" ]] || { echo "no $file" >&2; exit 1; }
    grep -q '^## \[Unreleased\]' "$file" || { echo "$file has no '## [Unreleased]' heading" >&2; exit 1; }
    if grep -q "^## \[$version\]" "$file"; then echo "$file already has a [$version] section" >&2; exit 1; fi
    check
    tmp="$(mktemp)" new="$(mktemp)"; trap 'rm -f "$tmp" "$new"' EXIT
    body="$(assembled)"
    [[ -n "$body" ]] || { echo "nothing under '## [Unreleased]' in $file and no fragments in $dir/: add the user-visible changes first" >&2; exit 1; }
    # Unreleased's old body out; the version heading and the assembled body in.
    # (Through the environment: awk -v would read backslashes in the entries as escapes.)
    BODY="$body" awk -v v="$version" -v d="$date" '
      /^## \[Unreleased\]/ {print; print ""; print "## [" v "] - " d; print ""; print ENVIRON["BODY"]; print ""; skip=1; next}
      skip && /^## \[/ {skip=0}
      !skip' "$file" > "$new"
    cat "$new" > "$file"
    while IFS= read -r f; do rm -- "$f"; done < <(fragments)
    ;;
  *) echo "unknown command: $cmd" >&2; exit 2 ;;
esac
