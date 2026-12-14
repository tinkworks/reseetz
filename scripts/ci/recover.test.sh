#!/usr/bin/env bash
# Test for recover.sh: captured stderr for each signature, then the run-fix-retry loop against a
# stand-in step and a stand-in cargo that record what they were asked to do.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0
no() { echo "FAIL: $*" >&2; fail=1; }

[[ -x "$here/recover.sh" ]] || no "recover.sh is not executable"

is() {
  local want=$1 got
  got=$("$here/recover.sh" --classify)
  [[ "$got" == "$want" ]] || no "want '$want', got '$got'"
}

is "stale-crate serde demo_core" <<'EOF'
   Compiling demo-core v0.1.0 (/w/crates/demo-core)
error[E0460]: found possibly newer version of crate `serde` which `demo_core` depends on
  --> crates/demo-server/src/lib.rs:3:5
   |
   = note: perhaps that crate needs to be recompiled?
error: could not compile `demo-server` (lib) due to 1 previous error
EOF

is "stale-crate tokio" <<'EOF'
error[E0786]: found invalid metadata files for crate `tokio`
  |
  = note: failed to mmap file '/w/target/debug/deps/libtokio-0f3c.rlib'
EOF

# The stale crate is the toolchain's own: nothing `cargo clean -p` can reach.
is "stale-crate" <<'EOF'
error[E0460]: found possibly newer version of crate `std` which `core` depends on
EOF

is incremental <<'EOF'
thread 'rustc' panicked at compiler/rustc_incremental/src/persist/save.rs:57:9:
assertion failed: dep graph
error: the compiler unexpectedly panicked. this is a bug.
note: we would appreciate a bug report
EOF

is incremental <<'EOF'
error: internal compiler error: encountered incremental compilation error with mir_built(...)
  = note: please follow the instructions below to create a bug report with the provided information
  = note: rustc_incremental: the dep-graph node was not found
EOF

is incremental <<'EOF'
error: failed to write bytecode to /w/target/debug/deps/demo_core-9a1.demo_core.3c2-cgu.0.rcgu.bc: No such file or directory (os error 2)
EOF

is "missing-target aarch64-apple-darwin" <<'EOF'
error[E0463]: can't find crate for `core`
  |
  = note: the `aarch64-apple-darwin` target may not be installed
  = help: consider downloading the target with `rustup target add aarch64-apple-darwin`
EOF

is missing-target <<'EOF'
error[E0463]: can't find crate for `std`
EOF

# simee #1507: a truncated trait.impl file left rustdoc unable to parse it on the next run.
is doc <<'EOF'
error: invalid template: "/w/target/doc/trait.impl/core/clone/trait.Clone.js"
EOF

is doc <<'EOF'
error: failed to create or modify "/w/target/ci/doc/search-index.js": Permission denied (os error 13)
EOF

is no-space <<'EOF'
error: failed to write /w/target/debug/deps/libdemo_core-1.rmeta: No space left on device (os error 28)
EOF

is lock <<'EOF'
    Blocking waiting for file lock on build directory
Error: The operation was canceled.
EOF

# Ordinary failures are not a cache's fault: never retried.
is none <<'EOF'
error[E0308]: mismatched types
 --> crates/demo-core/src/lib.rs:1:14
error: could not compile `demo-core` (lib) due to 1 previous error
EOF

is none <<'EOF'
error[E0463]: can't find crate for `serde_json`
EOF

is none <<'EOF'
        FAIL [   0.012s] demo-core clock::tests::advances
error: test run failed
EOF

is none </dev/null

# The loop: a step that fails once with a signature, then passes; a cargo that records `clean`.
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/target/debug/incremental/demo_core-1" "$tmp/target/x86_64-unknown-linux-gnu/ci/incremental" \
  "$tmp/target/debug/deps" "$tmp/target/doc/trait.impl" "$tmp/outside/incremental"
cat >"$tmp/bin/cargo" <<'STUB'
#!/usr/bin/env bash
echo "cargo $*" >>"$CALLS"
# The package is `demo-core`; its crate, `demo_core`.
[[ "$*" != *"-p demo_core" ]]
STUB
# Fails with the stderr in $STEP_ERR while $STEP_ERR exists (removing it), then passes.
cat >"$tmp/step" <<'STUB'
#!/usr/bin/env bash
echo "step" >>"$CALLS"
if [[ -e "$STEP_ERR" ]]; then
  cat "$STEP_ERR" >&2
  [[ -n "${STEP_AGAIN:-}" ]] || rm "$STEP_ERR"
  exit 101
fi
echo built
STUB
chmod +x "$tmp/bin/cargo" "$tmp/step"

# step <stderr> [step args...]
step() {
  printf '%s\n' "$1" >"$tmp/err"
  : >"$tmp/calls"
  PATH="$tmp/bin:$PATH" CALLS="$tmp/calls" STEP_ERR="$tmp/err" CARGO_TARGET_DIR="$tmp/target" \
    "$here/recover.sh" "$tmp/step" "${@:2}" 2>"$tmp/stderr"
}

out=$(step 'error[E0460]: found possibly newer version of crate `serde` which `demo_core` depends on') ||
  no "stale-crate: the retry passed, want exit 0"
[[ "$out" == built ]] || no "stale-crate: the retry's stdout, got '$out'"
[[ $(cat "$tmp/calls") == $'step\ncargo clean -p serde\ncargo clean -p demo_core\ncargo clean -p demo-core\nstep' ]] ||
  no "stale-crate: want clean of serde and demo_core (as demo-core), one retry: $(cat "$tmp/calls")"
grep -q '^recover: stale-crate: retrying once' "$tmp/stderr" || no "stale-crate: says what it did: $(cat "$tmp/stderr")"
grep -q 'E0460' "$tmp/stderr" || no "the step's own stderr is still shown"

# `cargo clean -p` cleans only `dev` unless told the step's profile (CI builds with `ci`).
e0460='error[E0460]: found possibly newer version of crate `serde` which `demo_core` depends on'
step "$e0460" clippy --all-targets --profile ci -- -D warnings >/dev/null || no "stale-crate --profile: want exit 0"
[[ $(sed -n 2p "$tmp/calls") == "cargo clean --profile ci -p serde" ]] ||
  no "stale-crate --profile: want the step's profile passed to clean: $(cat "$tmp/calls")"
step "$e0460" nextest run --cargo-profile ci --profile nextest-ci >/dev/null || no "stale-crate nextest: want exit 0"
[[ $(sed -n 2p "$tmp/calls") == "cargo clean --profile ci -p serde" ]] ||
  no "stale-crate nextest: want --cargo-profile, not nextest's --profile: $(cat "$tmp/calls")"
step "$e0460" build --release >/dev/null || no "stale-crate --release: want exit 0"
[[ $(sed -n 2p "$tmp/calls") == "cargo clean --profile release -p serde" ]] ||
  no "stale-crate --release: want --profile release: $(cat "$tmp/calls")"
step "$e0460" clippy -- --profile not-cargo >/dev/null || no "stale-crate after --: want exit 0"
[[ $(sed -n 2p "$tmp/calls") == "cargo clean -p serde" ]] ||
  no "stale-crate after --: a flag past -- is not cargo's: $(cat "$tmp/calls")"

step "thread 'rustc' panicked at compiler/rustc_incremental/src/persist/save.rs" >/dev/null || no "incremental: want exit 0"
[[ ! -e "$tmp/target/debug/incremental" && ! -e "$tmp/target/x86_64-unknown-linux-gnu/ci/incremental" ]] ||
  no "incremental: every profile's incremental/ removed"
[[ -d "$tmp/target/debug/deps" && -d "$tmp/target/doc" ]] || no "incremental: removed more than incremental/"
[[ -d "$tmp/outside/incremental" ]] || no "incremental: touched a dir outside the target dir"
[[ $(grep -c '^step$' "$tmp/calls") == 2 ]] || no "incremental: one retry"

step 'error: invalid template: "/w/target/doc/trait.impl/x.js"' >/dev/null || no "doc: want exit 0"
[[ ! -e "$tmp/target/doc" && -d "$tmp/target/debug/deps" ]] || no "doc: target/doc removed, nothing else"

# Nothing left to remove: no retry, the step's status.
if step 'error: invalid template' >/dev/null; then no "doc with no doc dir: want the step's failure"; fi
[[ $(cat "$tmp/calls") == step ]] || no "doc with no doc dir: no retry: $(cat "$tmp/calls")"

# Never cleans, never retries.
set +e
STEP_AGAIN=1 step $'error[E0463]: can\'t find crate for `core`\n  = note: the `wasm32-unknown-unknown` target may not be installed' >/dev/null
status=$?
set -e
[[ $status == 101 ]] || no "missing-target: want the step's own status 101, got $status"
[[ $(cat "$tmp/calls") == step ]] || no "missing-target: ran only once, cleaned nothing: $(cat "$tmp/calls")"
grep -q 'rustup target add wasm32-unknown-unknown' "$tmp/stderr" || no "missing-target: names the fix: $(cat "$tmp/stderr")"

set +e
STEP_AGAIN=1 step 'error[E0308]: mismatched types' >/dev/null
status=$?
set -e
[[ $status == 101 && $(cat "$tmp/calls") == step ]] || no "a compile error: one run, its status; got $status, $(cat "$tmp/calls")"
grep -q '^recover:' "$tmp/stderr" && no "a compile error: says nothing: $(cat "$tmp/stderr")"

# Full disk: retried only when pruning freed something.
mkdir -p "$tmp/target/ci/incremental/big"
head -c 2097152 /dev/zero >"$tmp/target/ci/incremental/big/blob"
step 'error: failed to write x: No space left on device (os error 28)' >/dev/null || no "no-space: freed some, want a passing retry"
[[ ! -e "$tmp/target/ci/incremental" ]] || no "no-space: incremental/ pruned"
if STEP_AGAIN=1 step 'error: No space left on device' >/dev/null; then no "no-space, nothing to free: want failure"; fi
[[ $(cat "$tmp/calls") == step ]] || no "no-space, nothing to free: no retry: $(cat "$tmp/calls")"
# With target-cap.sh's stamp from the job's setup, a cross target the job didn't build is pruned too.
mkdir -p "$tmp/target/wasm32-unknown-unknown/debug/.fingerprint"
head -c 2097152 /dev/zero >"$tmp/target/wasm32-unknown-unknown/debug/blob"
find "$tmp/target" -exec touch -t 202001010000 {} +
touch -t 202101010000 "$tmp/target/.target-cap-stamp"
step 'error: No space left on device' >/dev/null || no "no-space, stale triple: freed some, want a passing retry"
[[ ! -e "$tmp/target/wasm32-unknown-unknown" && -d "$tmp/target/debug/deps" ]] ||
  no "no-space, stale triple: the unbuilt triple removed, nothing else"
rm "$tmp/target/.target-cap-stamp"

# A symlinked target dir: never removes through it.
mkdir -p "$tmp/real/debug/incremental"
ln -s "$tmp/real" "$tmp/link"
printf '%s\n' "thread 'rustc' panicked at compiler/rustc_incremental/x" >"$tmp/err"
: >"$tmp/calls"
PATH="$tmp/bin:$PATH" CALLS="$tmp/calls" STEP_ERR="$tmp/err" CARGO_TARGET_DIR="$tmp/link" STEP_AGAIN=1 \
  "$here/recover.sh" "$tmp/step" >/dev/null 2>&1 || true
[[ -d "$tmp/real/debug/incremental" ]] || no "symlinked target dir: removed through the link"

# A passing step: run once, untouched.
: >"$tmp/calls"
rm -f "$tmp/err"
PATH="$tmp/bin:$PATH" CALLS="$tmp/calls" STEP_ERR="$tmp/err" CARGO_TARGET_DIR="$tmp/target" "$here/recover.sh" "$tmp/step" >/dev/null ||
  no "a passing step: want exit 0"
[[ $(cat "$tmp/calls") == step ]] || no "a passing step: ran once"

[[ $fail == 0 ]] && echo "recover.sh: ok"
exit $fail
