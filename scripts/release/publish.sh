#!/usr/bin/env bash
# crates.io publishing, opt-in: a crate is publishable when it doesn't inherit or set
# `publish = false` (see README "Releases → crates.io"). With none publishable, every command is a
# no-op, so the release workflow runs this unconditionally.
#
# Usage: scripts/release/publish.sh <command>
#   list      "name version" of every publishable workspace crate
#   pending   the ones whose version is not on the index yet
#   package   cargo package --locked for every publishable crate (each built from its .crate)
#   semver    cargo semver-checks for pending crates that already have a release (the baseline)
#   released  "name version" of every publishable crate with at least one release on the index
#   api       cargo semver-checks for every released crate, run on PRs: while the version is still
#             the published one, as a minor release (any breaking change fails); once bumped, as the
#             bump says
#   publish   one cargo publish --locked -p a -p b ... for the pending crates
#   unpublished  names of publishable crates with no version on the index at all: trusted
#             publishing can't create a crate, so these need a first publish by hand
#             (scripts/release/first-publish.sh)
#
# `publish` is resumable: crates already on the index are skipped, so rerunning a release after a
# rate limit or network failure carries on where it stopped, and a rerun of a finished release
# publishes nothing and succeeds. With several -p, cargo publishes in dependency order and waits
# for each crate to reach the index.
#
# Env: CRATES_INDEX  sparse index URL, or a local directory laid out the same way (tests);
#                    default https://index.crates.io
#      CARGO         cargo binary (default cargo); CARGO_REGISTRY_TOKEN for `publish`.
set -euo pipefail
# Needs bash 4.4+ (inherit_errexit, mapfile); macOS ships 3.2: `brew install bash`.
if ((BASH_VERSINFO[0] < 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] < 4))); then
  echo "$(basename "$0") needs bash 4.4 or newer, not $BASH_VERSION (macOS: brew install bash)" >&2
  exit 2
fi
# Errors inside $(...) must stop the run too (an index error must never read as "unpublished").
shopt -s inherit_errexit

cmd="${1:?usage: publish.sh list|pending|package|semver|released|api|publish|unpublished}"
index="${CRATES_INDEX:-https://index.crates.io}"
cargo="${CARGO:-cargo}"

# name<TAB>version for each workspace member whose `publish` is unset (null) or a registry list
# that includes crates.io. `publish = false` shows up as [] in cargo metadata.
list() {
  "$cargo" metadata --no-deps --format-version 1 | python3 -c '
import json, sys
m = json.load(sys.stdin)
members = set(m["workspace_members"])
for p in sorted(m["packages"], key=lambda p: p["name"]):
    reg = p.get("publish")
    if p["id"] in members and (reg is None or "crates-io" in reg):
        print(p["name"] + "\t" + p["version"])
'
}

# The sparse index path of a crate: 1/a, 2/ab, 3/a/abc, ab/cd/abcd...
index_path() {
  local n="${1,,}"
  case ${#n} in
    1) echo "1/$n" ;;
    2) echo "2/$n" ;;
    3) echo "3/${n:0:1}/$n" ;;
    *) echo "${n:0:2}/${n:2:2}/$n" ;;
  esac
}

# Prints the crate's index file (one JSON line per version); empty when the crate is not on the
# index. Any other failure stops the run: never guess that a crate is unpublished.
index_entry() {
  local path
  path=$(index_path "$1")
  if [[ "$index" != *://* ]]; then
    [[ -f "$index/$path" ]] && cat "$index/$path"
    return 0
  fi
  local tmp code
  tmp=$(mktemp)
  code=$(curl -sS --retry 3 -o "$tmp" -w '%{http_code}' "$index/$path") || { rm -f "$tmp"; return 1; }
  case "$code" in
    200) cat "$tmp" ;;
    404) ;;
    *) rm -f "$tmp"; echo "index lookup for $1 returned HTTP $code" >&2; return 1 ;;
  esac
  rm -f "$tmp"
}

# Versions of a crate on the index, one per line.
published_versions() {
  index_entry "$1" | python3 -c '
import json, sys
for line in sys.stdin:
    if line.strip():
        print(json.loads(line)["vers"])
'
}

# name<TAB>version<TAB>has-earlier-release (yes/no) for each publishable crate not yet on the index.
pending() {
  local crates name version versions
  crates=$(list)
  [[ -n "$crates" ]] || return 0
  while IFS=$'\t' read -r name version; do
    versions=$(published_versions "$name")
    if ! grep -qxF -- "$version" <<<"$versions"; then
      if [[ -n "$versions" ]]; then echo "$name"$'\t'"$version"$'\t'yes; else echo "$name"$'\t'"$version"$'\t'no; fi
    else
      echo "$name $version is already on the index; skipping" >&2
    fi
  done <<<"$crates"
}

# name<TAB>version<TAB>current-version-published (yes/no) for each publishable crate with at least
# one release on the index.
released() {
  local crates name version versions
  crates=$(list)
  [[ -n "$crates" ]] || return 0
  while IFS=$'\t' read -r name version; do
    versions=$(published_versions "$name")
    [[ -n "$versions" ]] || continue
    if grep -qxF -- "$version" <<<"$versions"; then
      echo "$name"$'\t'"$version"$'\t'yes
    else
      echo "$name"$'\t'"$version"$'\t'no
    fi
  done <<<"$crates"
}

# Prints --allow-dirty when the git tree is clean. A file a crate lists in `include` but git
# ignores (reseetz-web's dist/, the release's copy of web/dist) is generated, and cargo counts it as an
# uncommitted change, so check the tree here instead: anything modified or untracked still stops
# the run. Outside a git work tree, prints nothing and cargo decides.
dirty_flag() {
  git rev-parse --is-inside-work-tree >/dev/null 2>&1 || return 0
  local changes
  changes=$(git status --porcelain --untracked-files=all)
  if [[ -n "$changes" ]]; then
    printf 'uncommitted changes; commit or remove them first:\n%s\n' "$changes" >&2
    return 1
  fi
  echo --allow-dirty
}

# -p a -p b ... from the first column of $1 (tab-separated lines). Capture the list in a variable
# first: a failure inside <(...) would be ignored, and an index error must stop the run.
pkg_args() {
  local name rest
  [[ -n "$1" ]] || return 0
  while IFS=$'\t' read -r name rest; do printf -- '-p\n%s\n' "$name"; done <<<"$1"
}

case "$cmd" in
  list)
    crates=$(list)
    [[ -z "$crates" ]] || tr '\t' ' ' <<<"$crates"
    ;;
  pending)
    todo=$(pending)
    [[ -z "$todo" ]] || cut -f1,2 <<<"$todo" | tr '\t' ' '
    ;;
  package)
    crates=$(list)
    mapfile -t args < <(pkg_args "$crates")
    if ((${#args[@]} == 0)); then echo "no publishable crates; nothing to package"; exit 0; fi
    flag=$(dirty_flag)
    "$cargo" package --locked ${flag:+"$flag"} "${args[@]}"
    ;;
  semver)
    # A crate's first release has no baseline to compare against, so it is skipped.
    todo=$(pending)
    mapfile -t args < <(pkg_args "$(awk -F'\t' '$3 == "yes"' <<<"$todo")")
    if ((${#args[@]} == 0)); then echo "no pending crate has an earlier release; nothing to check"; exit 0; fi
    for ((i = 1; i < ${#args[@]}; i += 2)); do
      "$cargo" semver-checks check-release -p "${args[i]}"
    done
    ;;
  unpublished)
    todo=$(pending)
    [[ -z "$todo" ]] || awk -F'\t' '$3 == "no" {print $1}' <<<"$todo"
    ;;
  released)
    done_=$(released)
    [[ -z "$done_" ]] || cut -f1,2 <<<"$done_" | tr '\t' ' '
    ;;
  api)
    # Between releases the version still equals the published one, so cargo can't tell what the
    # next release is: check it as a minor release, where any breaking change fails. A crate whose
    # version is already bumped (a release PR) is checked as that bump.
    done_=$(released)
    if [[ -z "$done_" ]]; then echo "no publishable crate has a release; nothing to check"; exit 0; fi
    while IFS=$'\t' read -r name _ unbumped; do
      if [[ "$unbumped" == yes ]]; then
        "$cargo" semver-checks check-release -p "$name" --release-type minor </dev/null
      else
        "$cargo" semver-checks check-release -p "$name" </dev/null
      fi
    done <<<"$done_"
    ;;
  publish)
    todo=$(pending)
    mapfile -t args < <(pkg_args "$todo")
    if ((${#args[@]} == 0)); then echo "nothing to publish: every publishable crate is on the index"; exit 0; fi
    flag=$(dirty_flag)
    "$cargo" publish --locked ${flag:+"$flag"} "${args[@]}"
    ;;
  *)
    echo "unknown command: $cmd (list|pending|package|semver|released|api|publish)" >&2
    exit 2
    ;;
esac
