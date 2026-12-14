#!/usr/bin/env bash
# Prove the template renames cleanly: clone HEAD into a throwaway directory, run init.py with a
# crate prefix and a binary name that differ, and MIT alone where the template is dual-licensed,
# then require that nothing still names the template, that a second run changes nothing, that the
# written rules (repo-rules.toml) still hold, and that the renamed workspace builds, passes its
# tests (the license checks among them) and its dependency policy. CI's Template workflow runs
# this; locally it checks HEAD, not the working tree.
#
#   scripts/template/check.sh [--no-test]     --no-test: rename and leftover checks only (no cargo)
set -euo pipefail

run_tests=1 cargo_flag=()
# Without the tests, nothing needs a toolchain: skip init's re-lock and rustfmt too.
[[ "${1:-}" == "--no-test" ]] && run_tests=0 cargo_flag=(--no-cargo)

root=$(git rev-parse --show-toplevel)
dir=$(mktemp -d "${TMPDIR:-/tmp}/template-check.XXXXXX")
trap 'rm -rf "$dir"' EXIT
# An archive of HEAD in a fresh repository: works from a shallow CI checkout or a worktree, and
# the commits below never touch this repository.
mkdir "$dir/acme"
git -C "$root" archive HEAD | tar -x -C "$dir/acme"
cd "$dir/acme"
commit() { git add -A && git -c user.name=template-check -c user.email=template-check@example.invalid commit -qm "$1"; }
git init -q && commit template

init() { python3 scripts/template/init.py --name acme --bin ac --repo example/acme-tools --license mit --strict ${cargo_flag[@]+"${cargo_flag[@]}"}; }

# Before anything is renamed: a license choice whose file is gone fails without writing a thing.
echo "== --license dual without LICENSE-APACHE (must fail, tree untouched)"
git rm -q LICENSE-APACHE && commit no-apache
if out=$(python3 scripts/template/init.py --name acme --bin ac --repo example/acme-tools --license dual --no-cargo 2>&1); then
  echo "check: --license dual passed without LICENSE-APACHE" >&2; exit 1
fi
grep -q 'needs LICENSE-APACHE' <<<"$out" || { echo "check: unexpected failure: $out" >&2; exit 1; }
[[ -z "$(git status --porcelain)" ]] || { echo "check: the failed init left changes" >&2; git status --short >&2; exit 1; }
git reset -q --hard HEAD~1

echo "== init"
init
commit init

echo "== init again (must change nothing)"
again=$(init)
echo "$again"
grep -q '^init: 0 files edited, 0 paths moved$' <<<"$again" || { echo "check: a second init changed the tree" >&2; exit 1; }

echo "== the written rules hold on the renamed tree"
REPO_RULES_DIR="${REPO_RULES_DIR:-$root/target/tools}" scripts/ci/repo-rules.sh

[[ -d apps/ac && -d crates/acme-core && ! -e apps/rb ]] || { echo "check: paths were not renamed" >&2; exit 1; }
[[ "$(cat .github/home-repository)" == example/acme-tools ]] || { echo "check: .github/home-repository (the runner gate) was not renamed" >&2; exit 1; }
[[ "$(bash scripts/release/license.sh)" == MIT && -f LICENSE-MIT && ! -e LICENSE-APACHE && ! -e crates/acme-core/LICENSE-APACHE ]] ||
  { echo "check: --license mit did not leave MIT alone" >&2; exit 1; }

echo "== update.sh finds the template commit by its tree"
head=$(git -C "$root" rev-parse HEAD)
up=$(TEMPLATE_URL="$root" TEMPLATE_REF=HEAD scripts/template/update.sh 2>&1) || { echo "$up"; exit 1; }
echo "$up"
grep -qx "commit = \"$head\"" .template.toml || { echo "check: .template.toml should record $head" >&2; exit 1; }
grep -q '^Up to date with ' <<<"$up" || { echo "check: nothing to take from the commit it came from" >&2; exit 1; }
# A template diff is renamed file by file; the template's own machinery keeps its names.
own=$'diff --git a/scripts/template/init.py b/scripts/template/init.py\n OLD = "kaeawc", "rust-build", "rb"'
patch=$(printf '%s\n' $'diff --git a/crates/rb-core/src/lib.rs b/crates/rb-core/src/lib.rs\n+use rb_core::clock; // rb serve, RB_PORT' "$own" |
  python3 scripts/template/init.py --filter --name acme --bin ac --repo example/acme-tools)
want=$'diff --git a/crates/acme-core/src/lib.rs b/crates/acme-core/src/lib.rs\n+use acme_core::clock; // ac serve, ACME_PORT\n'"$own"
[[ "$patch" == "$want" ]] || { printf 'check: --filter gave\n%s\nwant\n%s\n' "$patch" "$want" >&2; exit 1; }
if ((run_tests)); then
  echo "== build and test"
  cargo check --locked --all-targets --all-features
  cargo nextest run --locked --all-features
  cargo deny --locked check
fi

# Last, since it changes the tree: strip.py knows the renamed paths (strip-check.sh tests it fully).
echo "== strip.py on the renamed tree"
all=$(python3 scripts/template/strip.py --list | grep -v '^[[:space:]]' | cut -d' ' -f1 | paste -sd, -)
python3 scripts/template/strip.py --drop "$all" --no-cargo
python3 scripts/template/strip.py --drop "$all" --no-cargo --check
