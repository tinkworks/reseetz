#!/usr/bin/env bash
# Run a cargo step; when it fails with a known broken-cache signature, apply that signature's narrow
# fix once and retry once, instead of `cargo clean` and a cold rebuild. Anything else, an ordinary
# compile error or a failing test, fails as it would have. The table is in docs/ci.md, "A broken
# target dir".
#
#   scripts/ci/recover.sh cargo clippy --all-targets      run, recover once, retry once
#   scripts/ci/recover.sh --classify <stderr.txt          print the signature (or `none`)
#
# Exit status: the command's, or the retry's when it retried. The target dir is CARGO_TARGET_DIR,
# else `target` at the repository root; fixes only remove paths inside it, and never through a
# symlink. Written for bash 3.2, the one macOS ships (no `mapfile`, `${x^^}`, or bare `"${a[@]}"` of
# an empty array under `set -u`).
set -uo pipefail

# Crates that come with the toolchain: `cargo clean -p` can't touch them.
toolchain_crate() { [[ $1 =~ ^(std|core|alloc|proc_macro|test|compiler_builtins|panic_unwind|panic_abort)$ ]]; }

# stdin: a failed step's stderr. stdout: one line, `<signature> [arg...]`, or `none`. First match
# wins, most fundamental first: a full disk causes the others' symptoms.
classify() {
  local log crates=() c t
  log=$(cat)
  if grep -q 'No space left on device' <<<"$log"; then
    echo no-space
  elif grep -Eq "^error\[E0463\]: can't find crate for \`(core|std|alloc)\`" <<<"$log"; then
    t=$(grep -Eo "the \`[^\`]+\` target may not be installed" <<<"$log" | head -1 | cut -d'`' -f2)
    echo "missing-target${t:+ $t}"
  elif grep -Eq '^error\[E0(460|786)\]' <<<"$log"; then
    # E0460 names the newer crate and the crate depending on it; E0786 the crate with bad metadata.
    while read -r c; do
      toolchain_crate "$c" || [[ " ${crates[*]-} " == *" $c "* ]] || crates+=("$c")
    done < <(grep -E '^error\[E0(460|786)\]' <<<"$log" | grep -Eo '`[A-Za-z0-9_-]+`' | tr -d '`')
    echo "stale-crate${crates[*]+ ${crates[*]}}"
  elif grep -Eq 'rustc_incremental|dep[ _-]graph|failed to write bytecode' <<<"$log" &&
    grep -Eq 'internal compiler error|panicked|failed to write bytecode' <<<"$log"; then
    echo incremental
  elif grep -Eq 'invalid template|trait\.impl' <<<"$log" ||
    grep -Eq "^error.*(failed to|couldn't|could not).*[/\\\\]doc[/\\\\]" <<<"$log"; then
    echo doc
  elif grep -Eq 'Blocking waiting for file lock' <<<"$log"; then
    echo lock
  else
    echo none
  fi
}

if [[ "${1:-}" == --classify ]]; then
  classify
  exit 0
fi
(($# > 0)) || { echo "usage: recover.sh <command>... | --classify <stderr" >&2; exit 2; }

here=$(cd "$(dirname "$0")" && pwd)
root=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
target=${CARGO_TARGET_DIR:-$root/target}
[[ "$target" == /* ]] || target=$PWD/$target

log=$(mktemp)
trap 'rm -f "$log"' EXIT

# Runs "$@" with stderr both shown and captured in $log; returns its status.
run() {
  local s
  { "$@" 2>&1 1>&3 3>&- | tee "$log" >&2; } 3>&1
  s=${PIPESTATUS[0]}
  return "$s"
}

say() { echo "recover: $*" >&2; }

# Removes each path, if it lies inside the target dir and the target dir is a real directory.
remove() {
  local p
  if [[ -L "$target" || ! -d "$target" ]]; then
    say "not touching $target: not a directory, or a symlink"
    return 1
  fi
  for p in "$@"; do
    [[ -e "$p" || -L "$p" ]] || continue
    case "$p" in
      "$target"/*) ;;
      *) say "not removing $p: outside $target"; continue ;;
    esac
    [[ "$p" != *..* ]] || { say "not removing $p: has .."; continue; }
    say "removing $p"
    rm -rf -- "$p"
  done
}

# Every profile's (and every target triple's) directories of one name: target/<profile>/<name>,
# target/<triple>/<profile>/<name>, and target/<name> for `doc`.
dirs_named() {
  [[ -d "$target" && ! -L "$target" ]] || return 0
  find "$target" -mindepth 1 -maxdepth 3 -type d -name "$1" -prune -print 2>/dev/null
}

# stdin: paths, one per line. Appends them to the array `ds`.
read_paths() {
  local p
  while IFS= read -r p; do
    [[ -z "$p" ]] || ds+=("$p")
  done
}

kb() { du -sk "$target" 2>/dev/null | cut -f1; }

# The cargo profile the step builds with, or nothing for `dev`: `cargo clean -p` cleans only `dev`
# unless given `--profile`. Stops at `--` (rustc's flags follow); in nextest `--profile` is
# nextest's own, so there only `--cargo-profile` counts.
step_profile() {
  local a prev='' profile='' nextest=''
  for a in "$@"; do
    [[ "$a" != -- ]] || break
    [[ "$a" != nextest ]] || nextest=1
    case "$prev" in
      --cargo-profile) profile=$a ;;
      --profile) [[ -n "$nextest" ]] || profile=$a ;;
    esac
    case "$a" in
      --cargo-profile=*) profile=${a#*=} ;;
      --profile=*) [[ -n "$nextest" ]] || profile=${a#*=} ;;
      --release | -r) profile=release ;;
    esac
    prev=$a
  done
  echo "$profile"
}

run "$@"
status=$?
((status != 0)) || exit 0

read -r sig args < <(classify <"$log")
read -r -a args <<<"${args:-}"
case "$sig" in
  none) exit "$status" ;;
  missing-target)
    say "the standard library for ${args[0]:-the target} is missing: rustup target add ${args[0]:-<triple>}; not cleaning, not retrying"
    exit "$status"
    ;;
  lock)
    say "a cargo file lock was held; holders:"
    lockfiles=$(find "$target" -maxdepth 3 -name .cargo-lock 2>/dev/null)
    if [[ -n "$lockfiles" ]] && command -v fuser >/dev/null; then
      # shellcheck disable=SC2086 # one path per word: target paths have no spaces in CI
      fuser -v $lockfiles >&2 2>&1 || true
    else
      pgrep -a -x cargo >&2 || say "no cargo process found"
    fi
    say "the lock is left in place; not retrying"
    exit "$status"
    ;;
  stale-crate)
    ((${#args[@]} > 0)) || { say "stale metadata in toolchain crates only: rustup toolchain install; not retrying"; exit "$status"; }
    profile=$(step_profile "$@")
    clean=(cargo clean ${profile:+--profile "$profile"})
    for c in "${args[@]}"; do
      say "${clean[*]} -p $c"
      # A crate name has underscores where its package may have hyphens.
      "${clean[@]}" -p "$c" 2>/dev/null || "${clean[@]}" -p "${c//_/-}" 2>/dev/null || say "could not clean $c"
    done
    ;;
  incremental)
    ds=()
    read_paths < <(dirs_named incremental)
    ((${#ds[@]} > 0)) || { say "no incremental dir under $target; not retrying"; exit "$status"; }
    remove "${ds[@]}"
    ;;
  doc)
    ds=()
    read_paths < <(dirs_named doc)
    ((${#ds[@]} > 0)) || { say "no doc dir under $target; not retrying"; exit "$status"; }
    remove "${ds[@]}"
    ;;
  no-space)
    before=$(kb)
    ds=()
    read_paths < <(dirs_named incremental)
    # Cross targets this job didn't build, when target-cap.sh stamped the job's start.
    read_paths < <(CARGO_TARGET_DIR=$target "$here/target-cap.sh" stale-triples)
    ((${#ds[@]} > 0)) && remove "${ds[@]}"
    after=$(kb)
    df -h "$target" >&2 2>/dev/null || true
    if [[ -z "$before" || -z "$after" || "$after" -ge "$before" ]]; then
      say "the disk is full and pruning freed nothing; not retrying"
      exit "$status"
    fi
    say "freed $(((before - after) / 1024)) MiB"
    ;;
esac

say "$sig: retrying once: $*"
run "$@"
