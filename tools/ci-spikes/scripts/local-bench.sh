#!/usr/bin/env bash
# shellcheck disable=SC2086 # $T (the timed command) and $WS (the workspace -p flags) split into words on purpose.
# Local cold and warm measurements of the PR `test` job's work (the template's
# rows L1–L12, deleted from docs/benchmarks.md). Run from a clean worktree of the commit to measure; writes hyperfine JSON
# and link/timing logs to OUT. Needs hyperfine, cargo-nextest, cargo-deny and, for the linker
# rows, mold on PATH. Summarize with: python3 -I hf.py OUT/*.json
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
O=${OUT:?set OUT}; mkdir -p "$O"
export CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
# Every link goes through a wrapper that logs its wall time (RESEETZ_LINKLOG) and can swap the linker
# (RESEETZ_LD); set it for every scenario so the fingerprints match.
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$here/timed-cc
WS=$(cargo metadata --no-deps --format-version 1 | python3 -I -c 'import json,sys; print(" ".join("-p "+p["name"] for p in json.load(sys.stdin)["packages"]))')
T='cargo nextest run --locked --cargo-profile ci --profile ci --cargo-quiet'
build() { $T --no-run; }
cargo fetch --locked -q
hyperfine --runs 3 --prepare "rm -rf $O/rustup-home" --export-json "$O/toolchain.json" \
  "env RUSTUP_HOME=$O/rustup-home rustup toolchain install $(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml) --profile minimal -c clippy,rustfmt"
rm -rf "$O/rustup-home"
hyperfine --runs 3 --prepare 'cargo clean -q' --export-json "$O/cold.json" "$T"
cargo clean -q; RESEETZ_LINKLOG=$O/link-cold.log cargo test --no-run --locked --profile ci --workspace --timings -q
cp target/cargo-timings/cargo-timing.html "$O/timing-cold.html"
# "CI-warm": dependencies built, workspace crates not (what rust-cache restores).
build; hyperfine --runs 5 --prepare "cargo clean -q --profile ci $WS" --export-json "$O/ciwarm.json" "$T"
cargo clean -q --profile ci $WS; RESEETZ_LINKLOG=$O/link-ciwarm.log cargo test --no-run --locked --profile ci --workspace --timings -q
cp target/cargo-timings/cargo-timing.html "$O/timing-ciwarm.html"
build; hyperfine --runs 5 --warmup 1 --export-json "$O/nochange.json" "$T"
for _ in 1 2 3 4 5; do $T 2>&1 | grep -E 'Summary \['; done | tee "$O/exec.txt"
hyperfine --runs 5 --warmup 1 --prepare 'echo "// bench $RANDOM" >> crates/reseetz-core/src/lib.rs' \
  --conclude 'git checkout -q -- crates/reseetz-core/src/lib.rs' --export-json "$O/edit-core.json" "$T"
hyperfine --runs 5 --warmup 1 --prepare 'echo "// bench $RANDOM" >> crates/reseetz-client/src/lib.rs' \
  --conclude 'git checkout -q -- crates/reseetz-client/src/lib.rs' --export-json "$O/edit-client.json" "$T"
for ld in bfd lld mold; do
  RESEETZ_LD=$ld RESEETZ_LINKLOG=$O/link-$ld.log hyperfine --runs 5 --warmup 1 \
    --prepare "cargo clean -q --profile ci $WS" --export-json "$O/ld-$ld.json" "$T"
done
cargo clippy --locked --all-targets --profile ci -q -- -D warnings
hyperfine --runs 3 --prepare "cargo clean -q --profile ci $WS" --export-json "$O/clippy-ciwarm.json" \
  "cargo clippy --locked --all-targets --profile ci -q -- -D warnings"
hyperfine --runs 5 --warmup 1 --export-json "$O/fmt.json" "cargo fmt --all --check"
hyperfine --runs 5 --warmup 1 --export-json "$O/deny.json" "cargo deny --locked check"
# An always-warm machine: dev profile, incremental on, after a one-line edit.
(unset CARGO_INCREMENTAL; cargo nextest run --cargo-quiet --no-run
 hyperfine --runs 5 --warmup 1 --export-json "$O/warm-dev.json" \
  --prepare 'echo "// bench $RANDOM" >> crates/reseetz-core/src/lib.rs' --conclude 'git checkout -q -- crates/reseetz-core/src/lib.rs' \
  -n 'reseetz-core edit, all tests' 'cargo nextest run --cargo-quiet' \
  --prepare 'echo "// bench $RANDOM" >> crates/reseetz-client/src/lib.rs' --conclude 'git checkout -q -- crates/reseetz-client/src/lib.rs' \
  -n 'reseetz-client edit, all tests' 'cargo nextest run --cargo-quiet' \
  --prepare 'echo "// bench $RANDOM" >> crates/reseetz-client/src/lib.rs' --conclude 'git checkout -q -- crates/reseetz-client/src/lib.rs' \
  -n 'reseetz-client edit, impacted packages' 'cargo nextest run --cargo-quiet -p reseetz-client -p reseetz-server -p reseetz')
