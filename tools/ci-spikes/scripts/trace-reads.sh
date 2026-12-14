#!/usr/bin/env bash
# shellcheck disable=SC2086 # $T (the timed command) and $WS (the workspace -p flags) split into words on purpose.
# Records which repository files each test reads at run time (strace), then replays a crate-graph
# impact classifier over history with that map (the template's rows K5–K7, deleted from docs/benchmarks.md).
#
#   OUT=/tmp/x tools/ci-spikes/scripts/trace-reads.sh <base..head>...
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); O=${OUT:?set OUT}; mkdir -p "$O"
export CARGO_INCREMENTAL=0
T='cargo nextest run --locked --cargo-profile ci --profile ci --cargo-quiet'
$T --no-run
strace -f -qq -y -e trace=openat,execve,clone,clone3,fork,vfork,stat,statx,newfstatat,readlink,access \
  -e signal=none -s 400 -o "$O/strace.txt" $T
python3 -I "$here/rtreads.py" "$O/strace.txt" . "$O/runtime-reads.json"
cargo nextest list --cargo-profile ci --message-format json --cargo-quiet >"$O/nextest-list.json"
python3 -I "$here/impact.py" "$(git rev-parse --show-toplevel)" "$O/impact.json" "$O/runtime-reads.json" "$@"
python3 -I "$here/impact-sum.py" "$O/impact.json" "$O/nextest-list.json" "$O/runtime-reads.json" "$(git rev-parse --show-toplevel)"
