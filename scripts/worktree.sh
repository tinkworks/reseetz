#!/usr/bin/env bash
# One worktree per branch, all under one directory, each with its own target/.
# See docs/development.md, "Working in several worktrees".
#
#   scripts/worktree.sh NAME            new worktree <root>/NAME on a new branch NAME from $BASE
#   scripts/worktree.sh --reuse OLD NAME  switch finished worktree <root>/OLD to branch NAME,
#                                       keeping its warm target/ (it stays at the same path)
#
# <root> is $RESEETZ_WORKTREES, default: <this repo's parent>/<repo name>.worktrees.
# $BASE defaults to origin/main (fetched first when it names origin).
set -euo pipefail

usage() {
    sed -n '5,7p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

repo=$(git rev-parse --path-format=absolute --git-common-dir)
repo=$(cd "$repo/.." && pwd)
root=${RESEETZ_WORKTREES:-$(dirname "$repo")/$(basename "$repo").worktrees}
base=${BASE:-origin/main}

valid_name() {
    [[ $1 =~ ^[A-Za-z0-9._/-]+$ && $1 != *..* ]] || { echo "worktree.sh: bad name: $1" >&2; exit 2; }
}

fetch_base() {
    if [[ $base == origin/* ]]; then
        git -C "$repo" fetch -q origin "${base#origin/}"
    fi
}

hints() {
    local dir=$1
    echo "worktree: $dir"
    if [[ -z ${RUSTC_WRAPPER:-} ]]; then
        if command -v sccache >/dev/null; then
            echo "hint: export RUSTC_WRAPPER=sccache  # share compiled registry deps across worktrees"
        else
            echo "hint: make tools && export RUSTC_WRAPPER=sccache  # share compiled deps across worktrees"
        fi
    fi
    if [[ $(uname -s) == Darwin ]]; then
        echo "hint: add $root to System Settings > Spotlight > Search Privacy so it skips build output"
    fi
}

case ${1:-} in
"" | -h | --help) usage ;;
--reuse)
    [[ $# -eq 3 ]] || usage
    old=$2 name=$3
    valid_name "$old"
    valid_name "$name"
    dir=$root/$old
    [[ -d $dir ]] || { echo "worktree.sh: no worktree at $dir" >&2; exit 1; }
    if [[ -n $(git -C "$dir" status --porcelain) ]]; then
        echo "worktree.sh: $dir has uncommitted changes; commit or stash them first" >&2
        exit 1
    fi
    fetch_base
    git -C "$dir" checkout -q -B "$name" "$base"
    ;;
*)
    [[ $# -eq 1 ]] || usage
    name=$1
    valid_name "$name"
    dir=$root/$name
    [[ ! -e $dir ]] || { echo "worktree.sh: $dir already exists" >&2; exit 1; }
    fetch_base
    mkdir -p "$root"
    git -C "$repo" worktree add -q -b "$name" "$dir" "$base"
    ;;
esac
hints "$dir"
