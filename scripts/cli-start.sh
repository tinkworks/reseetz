#!/usr/bin/env bash
# Time `reseetz` process start-up against the process floor (`/bin/true`, `/usr/bin/true` on macOS), for docs/benchmarks.md.
#
# Usage: scripts/cli-start.sh [-r ROUNDS] [-n RUNS] [RESEETZ_BINARY]
#
# Builds the release `reseetz` unless RESEETZ_BINARY is given. Runs hyperfine with `-N` (no shell, so the
# shell's own start-up isn't counted), ROUNDS times, and prints each command's median over all
# runs, its range, and the host load before and after. See docs/development.md#cli-cold-start.
set -euo pipefail

rounds=3
runs=200
while getopts "r:n:" opt; do
  case "$opt" in
    r) rounds=$OPTARG ;;
    n) runs=$OPTARG ;;
    *) echo "usage: $0 [-r ROUNDS] [-n RUNS] [RESEETZ_BINARY]" >&2; exit 2 ;;
  esac
done
shift $((OPTIND - 1))

command -v hyperfine >/dev/null || { echo "needs hyperfine (cargo binstall hyperfine)" >&2; exit 1; }
if [ $# -ge 1 ]; then
  cli=$1
else
  cargo build --release --locked -q -p reseetz
  cli="${CARGO_TARGET_DIR:-target}/release/reseetz"
fi

floor=/bin/true
[ -x "$floor" ] || floor=/usr/bin/true

out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
# A key and a receipt to read: nothing of the user's.
"$cli" key new --file "$out/keys/key.pk8" >/dev/null 2>&1
python3 -c 'import sys; sys.stdout.buffer.write(bytes.fromhex(sys.stdin.read()))' \
  < "$(dirname "$0")/../docs/receipt-examples/complete-exchange.hex" > "$out/example.receipt"
mkdir "$out/runs"
echo "load before: $(cut -d' ' -f1-3 /proc/loadavg 2>/dev/null || uptime)"
for i in $(seq "$rounds"); do
  hyperfine -N --style none --warmup 20 --runs "$runs" --export-json "$out/runs/$i.json" \
    "$floor" "$cli --version" "$cli key show --file $out/keys/key.pk8" "$cli verify $out/example.receipt" >/dev/null
done
echo "load after:  $(cut -d' ' -f1-3 /proc/loadavg 2>/dev/null || uptime)"

python3 - "$out/runs" "$floor" <<'EOF'
import json, os, statistics, sys
pooled = {}
for f in sorted(os.listdir(sys.argv[1])):
    for r in json.load(open(os.path.join(sys.argv[1], f)))["results"]:
        pooled.setdefault(r["command"], []).extend(m["time_wall_clock"]["value"] for m in r["measurements"])
floor = statistics.median(pooled[sys.argv[2]])
for cmd, t in pooled.items():
    med = statistics.median(t)
    print(f"{med * 1e3:6.2f} ms  (+{(med - floor) * 1e3:.2f} over floor; {min(t) * 1e3:.2f}-{max(t) * 1e3:.2f} ms, n={len(t)})  {cmd}")
EOF
