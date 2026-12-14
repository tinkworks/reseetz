#!/usr/bin/env bash
# The pre-push gate: CI's own commands, fastest first, only the ones your change can affect,
# stopping at the first failure. Usage: scripts/prepush.sh [--quick] [--all] [--plan] [--attest]
#   --quick  fmt, host clippy and tests only (still change-aware)
#   --all    every step, whatever changed (what `make ci` runs)
#   --plan   print the steps it would run, run nothing
#   --attest check HEAD in a clean worktree of the commit, sign the result into refs/attest/<sha>
#            (key: $RESEETZ_ATTEST_KEY; docs/attest.md); --publish REMOTE also pushes that ref on a pass
# Changed files: everything since the merge-base with $PREPUSH_BASE (default origin/main), plus
# uncommitted and untracked files. Prose no test reads runs nothing. Each step prints a whole
# "start" line before it runs (a hung step is named) and its wall time after; a failure prints the
# step's output and a one-line `rerun:` command. Installed as the pre-push hook by
# scripts/install-hooks.sh; skip it once with `git push --no-verify`.
# Left to CI: coverage, Postgres/Valkey integration, per-feature builds, cross-target clippy, semver,
# the formal checks (scripts/verify.sh) and the jobs of the other workflows.
# Portable to macOS's bash 3.2: no associative arrays, no mapfile.
set -euo pipefail

# This file's directory, also when prepush.test.sh sources it.
PREPUSH_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

# Steps in run order: cheapest first, so the common failure (formatting) costs seconds.
ALL_STEPS="fmt
fmt-desktop # strip:desktop
script-tests unsafe repo-rules lock-rules lint-scripts deny shear clippy clippy-all-features doc
types # strip:web
test
web # strip:web
desktop-clippy desktop-test # strip:desktop
"
QUICK_STEPS="fmt
fmt-desktop # strip:desktop
clippy test"
# Checks of CI's `static` job that run only there, each with the reason. Every other check of that
# job is a step above (static_checks), and scripts/prepush.test.sh compares the two lists with the
# workflow, so a check added to one side alone fails it.
# shellcheck disable=SC2034 # read by prepush.test.sh
CI_ONLY_STATIC="tla" # needs Java and a pinned tla2tools.jar; only when a spec changed (scripts/verify.sh)
# The words of a step list, without the strip markers (docs/strip.md).
steps_of() { printf '%s\n' "$1" | sed 's/#.*//' | xargs; }
ALL_STEPS="$(steps_of "$ALL_STEPS")"
QUICK_STEPS="$(steps_of "$QUICK_STEPS")"

# The command for a step: CI's. (CI also runs the tests under leak-check.sh with a fixed PBT_SEED.)
step_cmd() {
  case "$1" in
    fmt) echo "cargo fmt --all --check" ;;
    # rustfmt directly (not cargo fmt) so the desktop workspace's Rune git dep isn't fetched. # strip:desktop
    fmt-desktop) echo "rustfmt --check --edition 2024 desktop/src/main.rs" ;; # strip:desktop
    script-tests) echo "bash scripts/prepush.test.sh" ;;
    # --all only: its findings depend on the installed tools' versions (pins: ci/tools.txt).
    lint-scripts) echo "scripts/lint.sh" ;;
    unsafe) echo "scripts/check-unsafe.sh" ;;
    repo-rules) echo "scripts/ci/repo-rules.sh ${PREPUSH_BASE:-origin/main}" ;;
    lock-rules) echo "scripts/ci/lock-rules.sh ${PREPUSH_BASE:-origin/main}" ;;
    deny) echo "cargo deny --locked check" ;;
    shear) echo "cargo shear" ;;
    clippy) echo "cargo clippy --locked --all-targets --profile ci -- -D warnings" ;;
    clippy-all-features) echo "cargo clippy --locked --all-targets --all-features --profile ci -- -D warnings" ;;
    doc) echo "RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps --all-features --profile ci" ;;
    types) echo "make types-check" ;; # strip:web
    test)
      if command -v cargo-nextest >/dev/null 2>&1; then
        echo "cargo nextest run --locked --cargo-profile ci --profile ci"
      else
        echo "cargo test --locked --profile ci"
      fi ;;
    web) echo "make web-test" ;; # strip:web
    desktop-clippy) echo "cd desktop && cargo clippy --all-targets --profile ci -- -D warnings" ;; # strip:desktop
    desktop-test) echo "cd desktop && cargo test --profile ci" ;; # strip:desktop
    *) echo "unknown step: $1" >&2; return 2 ;;
  esac
}

# The names the `static` job gives the checks a step runs, or `-` for a step of another job.
static_checks() {
  case "$1" in
    fmt | unsafe | repo-rules | lock-rules | deny | shear) echo "$1" ;;
    fmt-desktop) echo "$1" ;; # strip:desktop
    lint-scripts) echo "actionlint shellcheck typos zizmor links scripts" ;;
    *) echo "-" ;;
  esac
}

# Why a step can't run here (a missing optional tool), or nothing when it can.
step_missing() {
  case "$1" in
    deny) command -v cargo-deny >/dev/null 2>&1 || echo "cargo-deny not installed: make tools" ;;
    unsafe)
      if ! python3 -c 'import tomllib' 2>/dev/null; then
        echo "needs python 3.11 or newer on PATH"
      else
        # CI still checks it. Any other failure is the step's own to report.
        "$PREPUSH_DIR/ci/pinned-binary.sh" tinkworks/repo-rules 2>&1 | grep 'no prebuilt binary' || true
      fi ;;
    # CI still checks them. Any other failure is the step's own to report. (The repositories are
    # spelled out: scripts/template/init.py keeps only those it knows.)
    repo-rules) "$PREPUSH_DIR/ci/pinned-binary.sh" tinkworks/repo-rules 2>&1 | grep 'no prebuilt binary' || true ;;
    lock-rules) "$PREPUSH_DIR/ci/pinned-binary.sh" tinkworks/lock-rules 2>&1 | grep 'no prebuilt binary' || true ;;
    shear) command -v cargo-shear >/dev/null 2>&1 || echo "cargo-shear not installed: cargo binstall cargo-shear" ;;
    web) command -v bun >/dev/null 2>&1 || echo "bun not installed" ;; # strip:web
  esac
  return 0
}

# Files that differ from the base: committed since the merge-base, uncommitted, untracked.
# PREPUSH_CHANGED (newline-separated paths, may be empty) replaces the git query, for tests.
changed_files() {
  if [[ -n "${PREPUSH_CHANGED+x}" ]]; then
    printf '%s\n' "$PREPUSH_CHANGED"
    return 0
  fi
  local base mb
  base="${PREPUSH_BASE:-origin/main}"
  if ! mb="$(git merge-base HEAD "$base" 2>/dev/null)"; then
    echo "prepush: no merge-base with $base; checking everything" >&2
    echo "*"
    return 0
  fi
  {
    # As changes.sh lists them: a rename at its old path too, and names unquoted.
    git -c core.quotePath=false diff --name-only --no-renames "$mb" HEAD
    git -c core.quotePath=false diff --name-only --no-renames HEAD
    git -c core.quotePath=false ls-files --others --exclude-standard
  } | sort -u
}

# The steps to run, one per line, for MODE (normal|quick|all) and the changed paths on stdin. Which
# path needs which check is in ci/paths.txt, which changes.sh reads (`--needs`).
# shellcheck disable=SC2034 # stripping a component (docs/strip.md) removes its flag's only reader
plan_steps() {
  local mode="$1" path needs check any=0 rust=0 desktop=0 unsafe=0 deny=0 types=0 web=0 self=0 test=0 all=0 steps step out
  # Read the answer whole first: a process substitution would drop changes.sh's exit status. If it
  # can't answer (ci/paths.txt missing or broken), check everything rather than nothing.
  if ! out=$("$PREPUSH_DIR/ci/changes.sh" --needs); then
    echo "prepush: scripts/ci/changes.sh --needs failed; checking everything" >&2
    all=1
  fi
  while IFS=$'\t' read -r path needs; do
    # No merge-base: changed_files says "*".
    [[ "$path" == "*" ]] && all=1
    [[ -n "$path" ]] && any=1
    for check in $needs; do
      case "$check" in
        # Tests read files outside the crates too (README.md, AGENTS.md, scripts/): run them for
        # every change CI runs them for.
        rust) test=1 ;;
        cargo) rust=1 ;;
        deny) deny=1 ;;
        types) types=1 ;;
        desktop) desktop=1 ;;
        web) web=1 ;;
        unsafe) unsafe=1 ;;
        prepush) self=1 ;;
      esac
    done
  done <<<"$out"
  [[ "$mode" == all ]] && all=1
  steps="$ALL_STEPS"
  [[ "$mode" == quick ]] && steps="$QUICK_STEPS"
  for step in $steps; do
    if [[ "$all" == 1 ]]; then echo "$step"; continue; fi
    case "$step" in
      test) [[ "$rust" == 1 || "$test" == 1 ]] && echo "$step" ;;
      fmt | clippy | clippy-all-features | doc) [[ "$rust" == 1 ]] && echo "$step" ;;
      fmt-desktop) [[ "$desktop" == 1 ]] && echo "$step" ;; # strip:desktop
      script-tests) [[ "$self" == 1 ]] && echo "$step" ;;
      unsafe) [[ "$rust" == 1 || "$desktop" == 1 || "$unsafe" == 1 ]] && echo "$step" ;;
      deny) [[ "$deny" == 1 ]] && echo "$step" ;;
      # Any file may be under a rule of repo-rules.toml; CI runs it on every change.
      repo-rules) [[ "$any" == 1 ]] && echo "$step" ;;
      # Cargo.lock, and the other lock files it checks against that one.
      lock-rules) [[ "$deny" == 1 ]] && echo "$step" ;;
      # A source edit can drop a dependency's last use.
      shear) [[ "$rust" == 1 || "$deny" == 1 ]] && echo "$step" ;;
      types) [[ "$types" == 1 ]] && echo "$step" ;; # strip:web
      web) [[ "$web" == 1 ]] && echo "$step" ;; # strip:web
      desktop-clippy | desktop-test) [[ "$desktop" == 1 ]] && echo "$step" ;; # strip:desktop
    esac
  done
  return 0
}

now_ms() {
  if [[ -n "${EPOCHREALTIME:-}" ]]; then
    local us="${EPOCHREALTIME/[.,]/}"
    echo $((10#$us / 1000))
  else
    echo $(($(date +%s) * 1000))
  fi
}

# 1234 -> 1.2s; 125000 -> 2m05s.
fmt_ms() {
  local ms="$1"
  if ((ms >= 60000)); then
    printf '%dm%02ds' $((ms / 60000)) $((ms % 60000 / 1000))
  else
    printf '%d.%ds' $((ms / 1000)) $((ms % 1000 / 100))
  fi
}

# The line after a step: "prepush: clippy ok 12.3s".
timing_line() {
  echo "prepush: $1 $2 $(fmt_ms "$3")"
}

# "ms step" lines on stdin -> "prepush: slowest: test 41.2s, clippy 12.0s, fmt 0.4s" (top 3).
slowest_summary() {
  local out="" ms step
  while read -r ms step; do
    [[ -z "$step" ]] && continue
    out="${out:+$out, }$step $(fmt_ms "$ms")"
  done < <(sort -rn | head -n 3)
  [[ -n "$out" ]] && echo "prepush: slowest: $out"
  return 0
}

# Run one step with its output captured; on failure print the output and how to rerun it.
run_step() {
  local step="$1" cmd start rc=0 log elapsed
  cmd="$(step_cmd "$step")"
  echo "prepush: $step ... start"
  log="$(mktemp)"
  start="$(now_ms)"
  bash -c "$cmd" >"$log" 2>&1 || rc=$?
  elapsed=$(($(now_ms) - start))
  if [[ "$rc" == 0 ]]; then
    timing_line "$step" ok "$elapsed"
  else
    cat "$log"
    timing_line "$step" FAILED "$elapsed"
    echo "rerun: $cmd"
  fi
  rm -f "$log"
  TIMINGS="${TIMINGS}${elapsed} ${step}"$'\n'
  return "$rc"
}

# Run the planned steps in order, stopping at the first failure.
run_plan() {
  local plan="$1" step why rc=0 start
  TIMINGS=""
  if [[ -z "$plan" ]]; then
    echo "prepush: nothing to check (no file this gate covers changed)"
    return 0
  fi
  start="$(now_ms)"
  for step in $plan; do
    why="$(step_missing "$step")"
    if [[ -n "$why" ]]; then
      echo "prepush: $step skipped ($why)"
      continue
    fi
    run_step "$step" || { rc=$?; break; }
  done
  printf '%s' "$TIMINGS" | slowest_summary
  if [[ "$rc" == 0 ]]; then
    timing_line all ok $(($(now_ms) - start))
  fi
  return "$rc"
}

# The steps that ran, from run_plan's TIMINGS ("ms step" lines), comma-separated in run order.
ran_steps() {
  local ms step out=""
  while read -r ms step; do
    [[ -n "$step" ]] && out="${out:+$out,}$step"
  done <<<"$TIMINGS"
  echo "$out"
}

# The signer: prints the attestation for commit $1, checks $2, result $3. Run in the worktree.
attest_sign() {
  cargo run --locked -q -p reseetz-attest --profile ci -- sign --key-file "$ATTEST_KEY" --commit "$1" --checks "$2" --result "$3"
}

# Stores attestation text $2 for commit $1 as refs/attest/<commit>: a parentless commit whose tree
# holds one file, `attestation`. Read one back: git show refs/attest/<commit>:attestation
store_attestation() {
  local sha="$1" blob tree commit
  blob="$(printf '%s\n' "$2" | git hash-object -w --stdin)"
  tree="$(printf '100644 blob %s\tattestation\n' "$blob" | git mktree)"
  commit="$(GIT_AUTHOR_NAME=reseetz-attest GIT_AUTHOR_EMAIL=reseetz-attest@localhost GIT_COMMITTER_NAME=reseetz-attest \
    GIT_COMMITTER_EMAIL=reseetz-attest@localhost git commit-tree --no-gpg-sign "$tree" -m "reseetz-attest $sha")"
  git update-ref "refs/attest/$sha" "$commit"
}

# --attest: run the plan for HEAD in a clean worktree of it (kept under the git dir, so its own
# target/ stays warm between pushes, and nothing uncommitted or ignored in your checkout is read),
# then sign (tree key, the steps that ran, tools hash, result). Returns the gate's status.
attest_head() {
  local mode="$1" remote="$2" sha wt plan rc=0 checks result att
  ATTEST_KEY="${RESEETZ_ATTEST_KEY:-$HOME/.config/reseetz-attest/key.pk8}"
  if [[ ! -f "$ATTEST_KEY" ]]; then
    echo "prepush: --attest needs a signing key at $ATTEST_KEY (RESEETZ_ATTEST_KEY): see docs/attest.md" >&2
    return 2
  fi
  sha="$(git rev-parse HEAD)"
  wt="$(git rev-parse --path-format=absolute --git-common-dir)/reseetz-attest/worktree"
  if [[ -e "$wt/.git" ]]; then
    git -C "$wt" checkout -q --force --detach "$sha"
    git -C "$wt" clean -q -f -d -x -e /target
  else
    git worktree add -q --detach "$wt" "$sha"
  fi
  echo "prepush: attesting $sha in $wt"
  cd "$wt"
  plan="$(changed_files | plan_steps "$mode")"
  run_plan "$plan" || rc=$?
  checks="$(ran_steps)"
  if [[ -z "$checks" ]]; then
    echo "prepush: no check ran: nothing to attest"
    return "$rc"
  fi
  result=pass
  [[ "$rc" == 0 ]] || result=fail
  att="$(attest_sign "$sha" "$checks" "$result")" || { echo "prepush: signing failed" >&2; return 2; }
  store_attestation "$sha" "$att"
  echo "prepush: attested $result ($checks): refs/attest/$sha"
  if [[ -n "$remote" && "$rc" == 0 ]]; then
    git push -q --no-verify "$remote" "refs/attest/$sha:refs/attest/$sha"
    echo "prepush: published refs/attest/$sha to $remote"
  fi
  return "$rc"
}

main() {
  local mode=normal plan_only=0 attest=0 remote="" arg plan
  while (($# > 0)); do
    arg="$1"
    shift
    case "$arg" in
      --quick | --all)
        [[ "$mode" == normal ]] || { echo "prepush: --quick and --all exclude each other" >&2; return 2; }
        mode="${arg#--}" ;;
      --plan) plan_only=1 ;;
      --attest) attest=1 ;;
      --publish)
        (($# > 0)) || { echo "prepush: --publish needs a remote" >&2; return 2; }
        remote="$1"
        shift ;;
      -h | --help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; return 0 ;;
      *) echo "prepush: unknown argument: $arg (try --help)" >&2; return 2 ;;
    esac
  done
  cd "$(git rev-parse --show-toplevel)"
  # A push from a linked worktree runs this hook with GIT_DIR set. Left in place, the tests' `git
  # init`, `commit` and `tag` in scratch directories would write to this repository instead.
  # shellcheck disable=SC2046 # a list of variable names
  unset $(git rev-parse --local-env-vars)
  if [[ -n "$remote" && "$attest" == 0 ]]; then
    echo "prepush: --publish goes with --attest" >&2
    return 2
  fi
  if [[ "$attest" == 1 && "$plan_only" == 0 ]]; then
    attest_head "$mode" "$remote"
    return
  fi
  plan="$(changed_files | plan_steps "$mode")"
  if [[ "$plan_only" == 1 ]]; then
    [[ -n "$plan" ]] && echo "$plan"
    return 0
  fi
  run_plan "$plan"
}

# Sourced by scripts/prepush.test.sh for its functions; run directly, it checks.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
