#!/usr/bin/env bash
# Times one-target work (one crate, one test, one fast PR check) for the template's rows U1-U9 and U11 (deleted from docs/benchmarks.md).
# Run it inside a 4-vCPU, 16 GB Ubuntu 24.04 machine, from a throwaway clean checkout: it edits
# files and restores them with `git checkout`. Needs hyperfine, lld, zstd, perl, cargo-nextest.
#
#   one-target-bench.sh [dev|lint|pr|ci|checkout]...   (default: all). RUNS=1 for a quick try.
#
# An edit is a real function-body change: one statement with a new random literal.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
[[ -z "$(git status --porcelain)" ]] || { echo "needs a clean checkout" >&2; exit 1; }
runs=${RUNS:-10}
out=${OUT:-$(mktemp -d)}
mkdir -p "$out"
# x86_64 Linux links with rust-lld by default; do the same on arm64.
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-Clink-arg=-fuse-ld=lld" CARGO_TERM_COLOR=never

cat >"$out/edit" <<'B'
#!/usr/bin/env bash
# edit FILE ANCHOR: put (or replace) one statement after the first line matching ANCHOR.
N="1_$((RANDOM % 900 + 100))_$((RANDOM % 900 + 100))" A="$2" perl -0pi -e \
  's/^([ \t]*)(.*?$ENV{A}.*?\n)(?:[ \t]*std::hint::black_box\([\d_]+_u64\);\n)?/$1$2$1std::hint::black_box($ENV{N}_u64);\n/m' "$1"
B
cat >"$out/append" <<'B'
#!/usr/bin/env bash
echo "// $RANDOM" >>"$1"
B
# What a fresh checkout does to cargo: every source file gets a new mtime.
cat >"$out/touch-all" <<'B'
#!/usr/bin/env bash
git ls-files -z '*.rs' '*.toml' | xargs -0 touch
B
cat >"$out/unpack" <<'B'
#!/usr/bin/env bash
zstd -dcq "$1" | tar xf - -C "$(mktemp -d -p "$(dirname "$1")")"
B
cat >"$out/pr" <<'B'
#!/usr/bin/env bash
# pr FILE CRATE TARGET...: the fast PR check for one changed crate, every part at once.
file=$1 crate=$2
shift 2
pids=()
rustfmt --check --edition 2024 "$file" & pids+=($!)
scripts/check-unsafe.sh & pids+=($!)
CARGO_TARGET_DIR=target/lint cargo clippy -q -p "$crate" --all-targets -- -D warnings & pids+=($!)
cargo test -q -p "$crate" "$@" & pids+=($!)
status=0
for p in "${pids[@]}"; do wait "$p" || status=1; done
exit "$status"
B
chmod +x "$out"/{edit,append,touch-all,unpack,pr}
stats=crates/reseetz-core/src/stats.rs env=apps/reseetz/src/cmd/env.rs
core="$out/edit $stats 'let s = s\\.trim\\(\\);'"
app="$out/edit $env 'let mut s = String::new\\(\\);'"
e2e="$out/append apps/reseetz/tests/e2e.rs"

bench() { # bench NAME PREPARE COMMAND
  hyperfine -N --warmup 1 --runs "$runs" --export-json "$out/$1.json" --prepare "$2" "$3" >"$out/$1.log" 2>&1 ||
    { echo "$1 failed:" >&2; tail -3 "$out/$1.log" >&2; exit 1; }
  git checkout -q .
  python3 -c 'import json,statistics as s,sys
t=json.load(open(sys.argv[1]))["results"][0]["times"]
print(f"{sys.argv[2]:28} {s.median(t):7.3f} s  ({min(t):.3f}-{max(t):.3f}, n={len(t)})")' "$out/$1.json" "$1"
}
one_core="-p reseetz-core --lib stats::tests::parses_durations -- --exact"
one_app="-p reseetz --bin reseetz cmd::env::tests::presets_render_expected_keys -- --exact"
one_e2e="-p reseetz --test e2e fallback_router_serves_unmatched_paths_but_api_keeps_json_404s -- --exact"
warm() { cargo test "$@" --no-run >/dev/null 2>&1; }
incremental() { export CARGO_PROFILE_CI_INCREMENTAL=true CARGO_TARGET_DIR=target/inc; }

dev() {
  cargo check --all-targets >/dev/null 2>&1
  warm; warm -p reseetz; warm -p reseetz-core
  bench check-noop true "cargo check --all-targets"
  bench check-core "$core" "cargo check -p reseetz-core"
  bench check-app "$app" "cargo check -p reseetz"
  bench check-all-after-core "$core" "cargo check --all-targets"
  bench test-core "$core" "cargo test $one_core"
  bench test-app "$app" "cargo test $one_app"
  bench e2e-after-e2e "$e2e" "cargo test $one_e2e"
  bench e2e-after-app "$app" "cargo test $one_e2e"
  bench e2e-after-core "$core" "cargo test $one_e2e"
}
lint() {
  export CARGO_TARGET_DIR=target/lint
  cargo clippy --all-targets -- -D warnings >/dev/null 2>&1
  cargo clippy -p reseetz --all-targets -- -D warnings >/dev/null 2>&1
  cargo clippy -p reseetz-core --all-targets -- -D warnings >/dev/null 2>&1
  bench clippy-core "$core" "cargo clippy -p reseetz-core --all-targets -- -D warnings"
  bench clippy-app "$app" "cargo clippy -p reseetz --all-targets -- -D warnings"
  bench clippy-all-after-core "$core" "cargo clippy --all-targets -- -D warnings"
  unset CARGO_TARGET_DIR
}
pr() {
  warm -p reseetz; warm -p reseetz-core
  CARGO_TARGET_DIR=target/lint cargo clippy -p reseetz --all-targets >/dev/null 2>&1
  CARGO_TARGET_DIR=target/lint cargo clippy -p reseetz-core --all-targets >/dev/null 2>&1
  bench pr-core "$core" "$out/pr $stats reseetz-core --lib"
  bench pr-app "$app" "$out/pr $env reseetz --bin reseetz"
}
ci_rows() { # ci_rows PREFIX
  warm --profile ci -p reseetz; warm --profile ci -p reseetz-core
  bench "$1-test-core" "$core" "cargo test --profile ci $one_core"
  bench "$1-test-app" "$app" "cargo test --profile ci $one_app"
  bench "$1-e2e-after-e2e" "$e2e" "cargo test --profile ci $one_e2e"
  bench "$1-e2e-after-core" "$core" "cargo test --profile ci $one_e2e"
}
ci() {
  ci_rows ci
  (incremental; ci_rows inc)
  for d in target/ci target/inc/ci; do
    tar cf - "$d" | zstd -q -3 -T4 >"$out/${d//\//-}.tzst"
    echo "$d: $(du -sm "$d" | cut -f1) MB, $(($(stat -c %s "$out/${d//\//-}.tzst") / 1000000)) MB compressed"
    bench "unpack-${d//\//-}" true "$out/unpack $out/${d//\//-}.tzst"
  done
}
checkout_rows() { # checkout_rows PREFIX
  warm --profile ci -p reseetz; warm --profile ci -p reseetz-core
  bench "$1-core" "$out/touch-all" "cargo test --profile ci $one_core"
  bench "$1-app" "$out/touch-all" "cargo test --profile ci $one_app"
  bench "$1-e2e" "$out/touch-all" "cargo test --profile ci $one_e2e"
}
checkout() {
  checkout_rows checkout-ci
  (incremental; checkout_rows checkout-inc)
}
[[ $# -gt 0 ]] || set -- dev lint pr ci checkout
for group in "$@"; do echo "== $group"; "$group"; done
echo "raw results: $out"
