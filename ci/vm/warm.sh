#!/usr/bin/env bash
# The `runner` account's half of the base VM: CI's tools at their pinned versions, then one GitHub
# runner directory per job, each with a checkout of main and that job's build already done. Run by
# scripts/ci/vm.py, for a new base and again whenever main has moved.
#
#   warm.sh <repository> <commit>
set -euo pipefail
repo=$1 commit=$2
name=${repo#*/}
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH" CARGO_TERM_COLOR=never CARGO_INCREMENTAL=0

# actions/checkout keeps a checkout whose remote is this URL, and git leaves the files that a pull
# request doesn't change alone. So their mtimes stay older than the build, and cargo reuses it.
checkout() {
  local dir=$1
  [[ -d "$dir/.git" ]] || git clone -q "https://github.com/$repo" "$dir"
  git -C "$dir" fetch -q origin "$commit"
  git -C "$dir" checkout -q --detach "$commit"
}

jobs=(static lint cross semver test ci)
for job in "${jobs[@]}"; do
  if [[ ! -d "$HOME/$job" ]]; then
    mkdir "$HOME/$job"
    # The runner writes next to its binaries, so each job gets its own copy of the small part.
    cp -R /opt/runner/. "$HOME/$job/"
  fi
  # `ci` only reads the other jobs' results, from a sparse checkout of its own.
  if [[ $job != ci ]]; then
    mkdir -p "$HOME/$job/_work/$name"
    checkout "$HOME/$job/_work/$name/$name"
  fi
done
at() { cd "$HOME/$1/_work/$name/$name"; }

at static
scripts/cloud-env-setup.sh --strict --no-warm
scripts/ci/vm-tools.sh --stamp

at lint
cargo fetch --locked
cargo clippy --locked --all-targets --profile ci
cargo clippy --locked --all-targets --all-features --profile ci
RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps --all-features --profile ci

at cross
scripts/cross-clippy.sh aarch64-apple-darwin --locked --all-features --profile ci
scripts/cross-clippy.sh x86_64-pc-windows-msvc --locked --all-features --profile ci

at test
cargo nextest run --locked --cargo-profile ci --profile ci --no-run

at static
cargo deny --locked check
