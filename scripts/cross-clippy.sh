#!/bin/sh
# Lints the workspace for another target from any host: macOS and Windows code from Linux, or
# Linux code from a Mac. No SDK, cross compiler or linker needed, since clippy stops before
# codegen. Extra arguments go to cargo, e.g.
#   scripts/cross-clippy.sh x86_64-pc-windows-msvc --all-features
# One target per run: for several at once, cargo turns on each dependency's features for all of
# them, which can hide a feature that one target lacks.
#
# Build scripts still run, and ring's compiles C for the target, which would need that target's
# libc headers. A check never links, so scripts/stub-cc.sh stands in for the C compiler and
# archiver and writes empty objects. Never use it for a real build.
set -eu
case "${1--}" in
  -*) echo "usage: $0 <target> [cargo args...]" >&2; exit 2 ;;
esac
target=$1
shift
rustup target add "$target" >/dev/null 2>&1 || rustup target add "$target"
stub=$(cd "$(dirname "$0")" && pwd)/stub-cc.sh
t=$(printf '%s' "$target" | tr - _)
export "CC_$t=$stub" "AR_$t=$stub"
exec cargo clippy --target "$target" --all-targets "$@" -- -D warnings
