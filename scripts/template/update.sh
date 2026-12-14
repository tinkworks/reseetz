#!/usr/bin/env bash
# The template's changes this project hasn't taken yet (docs/template.md, "Updating from the
# template"), in the paths a derived project shares with it: build and lint config, CI, scripts,
# the test kit, the development docs.
#
#   scripts/template/update.sh               list the template commits since the recorded one
#   scripts/template/update.sh --patch       their diff, renamed to this project: | git apply --reject
#   scripts/template/update.sh --mark [REF]  record REF (default: the template's main) as taken
#
# Reads .template.toml (written by init.py). The first run turns its `tree` into the template
# commit with that tree, the one the project was copied from. Adds a `template` remote if there
# is none. Env: TEMPLATE_URL (default https://github.com/<template>.git), TEMPLATE_REF (default
# main).
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

f=.template.toml
[[ -f "$f" ]] || { echo "update: no $f here (scripts/template/init.py writes it)" >&2; exit 2; }
get() { sed -n "s/^$1 = \"\(.*\)\"\$/\1/p" "$f"; }
set_line() { # set_line key value: replace the `tree` or `commit` line, or add one
  awk -v k="$1" -v v="$2" '/^(tree|commit) = / { if (!done) print k " = \"" v "\""; done = 1; next }
    { print } END { if (!done) print k " = \"" v "\"" }' "$f" >"$f.tmp"
  mv "$f.tmp" "$f"
}
template=$(get template) name=$(get name) bin=$(get bin) repo=$(get repo)
commit=$(get commit) tree=$(get tree)

git remote get-url template >/dev/null 2>&1 || git remote add template "${TEMPLATE_URL:-https://github.com/$template.git}"
# --update-shallow: from a shallow source (a CI checkout) git otherwise rejects the ref with only
# a warning.
git fetch -q --update-shallow template "+${TEMPLATE_REF:-main}:refs/remotes/template/main"
head=refs/remotes/template/main
git rev-parse -q --verify "$head^{commit}" >/dev/null || { echo "update: fetching the template gave no $head" >&2; exit 1; }

if [[ -z "$commit" ]]; then
  commit=$(git log --format='%H %T' "$head" | awk -v t="$tree" '$2 == t { print $1; exit }')
  if [[ -z "$commit" ]]; then
    echo "update: no commit of $template has tree $tree (was the tree changed before init.py ran?)." >&2
    echo "Set commit = \"<sha>\" in $f to the template commit you started from." >&2
    exit 1
  fi
  set_line commit "$commit"
  echo "update: started from $template@${commit:0:12}; recorded in $f (commit it)" >&2
fi

# Template-side paths: the diff is between two template commits, so they carry its names.
paths=(
  .cargo
  .config
  .editorconfig
  .gitattributes
  .github
  .gitignore
  .shellcheckrc
  Cargo.toml
  Makefile
  _typos.toml
  bacon.toml
  ci
  clippy.toml
  crates/rb-testkit
  deny.toml
  docs/ci.md
  docs/development.md
  docs/fuzzing.md
  docs/timing-tests.md
  docs/unsafe-boundaries.md
  # scripts/check-unsafe.sh needs its rule `unsafe`.
  repo-rules.toml
  rust-toolchain.toml
  rustfmt.toml
  scripts
  # Only the template itself uses these.
  ':!.github/workflows/template.yml'
  ':!scripts/template/check.sh'
)

case "${1:-}" in
  "")
    log=$(git log --no-merges --format='%h %s' "$commit..$head" -- "${paths[@]}")
    if [[ -z "$log" ]]; then
      echo "Up to date with $template@$(git rev-parse --short=12 "$head") in the shared paths."
    else
      echo "$log"
      echo
      echo "Take them: scripts/template/update.sh --patch | git apply --reject, review, commit, then --mark."
    fi
    ;;
  --patch)
    git diff "$commit" "$head" -- "${paths[@]}" |
      python3 "$(dirname "$0")/init.py" --filter --name "$name" --bin "$bin" --repo "$repo"
    ;;
  --mark)
    to=$(git rev-parse --verify "${2:-$head}^{commit}")
    set_line commit "$to"
    echo "update: recorded $template@${to:0:12} as taken in $f (commit it)"
    ;;
  *)
    sed -n '/^#   scripts/p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
    ;;
esac
