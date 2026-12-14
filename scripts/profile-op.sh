#!/usr/bin/env bash
# Where an operation's time goes: times it against production-sized state, samples the server
# with perf while it runs in a tight loop, and splits the samples into categories.
#
#   scripts/profile-op.sh [-u USERS] [-n CALLS] [-s SECONDS] [-t TOP] OP...
#   scripts/profile-op.sh -u 50000 healthz users-page users-deep users-create
#
# OPs are defined in scripts/profile/drive.py; categories in scripts/profile/categories.tsv.
# For each OP it prints the median and p90 of CALLS timed calls (one keep-alive connection from
# a Python client, after one warm-up call), the load average, and the category table. One
# `reseetz serve` (the normal release build; perf names frames from its symbols) serves every OP, seeded
# with USERS users first. -t TOP also lists the TOP frames behind each category, to check the map.
# Linux only: needs `perf` (linux-tools) and perf_event_paranoid <= 2.
# See docs/development.md, "Where an operation's time goes".
set -euo pipefail

users=50000 calls=200 secs=2 top=0
while getopts u:n:s:t: o; do
  case $o in u) users=$OPTARG ;; n) calls=$OPTARG ;; s) secs=$OPTARG ;; t) top=$OPTARG ;; *) exit 2 ;; esac
done
shift $((OPTIND - 1))
(($# > 0)) || { echo "usage: $0 [-u USERS] [-n CALLS] [-s SECONDS] [-t TOP] OP..." >&2; exit 2; }

# Ubuntu's /usr/bin/perf is a wrapper that refuses a kernel it has no package for (a cloud VM's);
# the versioned binary under /usr/lib/linux-tools still works, so take the first that runs.
perf=
for p in ${PERF:-} $(command -v perf || true) /usr/lib/linux-tools/*/perf; do
  if [[ -x $p ]] && "$p" --version >/dev/null 2>&1; then perf=$p && break; fi
done
[[ -n $perf ]] || { echo "needs perf (apt-get install linux-tools-generic, or set PERF)" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)

# The release profile keeps symbols and strips debuginfo (`strip = "debuginfo"`), so frames are
# named by function, not line; .eh_frame stays, which is what DWARF unwinding needs.
target=${CARGO_TARGET_DIR:-$root/target}
cargo build --release --locked -q -p reseetz --manifest-path "$root/Cargo.toml"

work=$(mktemp -d)
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
addr=127.0.0.1:$port
"$target/release/reseetz" serve --addr "$addr" --log warn >"$work/serve.log" 2>&1 &
server=$!
trap 'kill $server 2>/dev/null || true; wait $server 2>/dev/null || true; rm -rf "$work"' EXIT
for _ in $(seq 100); do
  python3 -c "import socket; socket.create_connection(('127.0.0.1', $port), 1)" 2>/dev/null && break
  sleep 0.1
done

echo "seeding $users users..." >&2
python3 "$here/profile/drive.py" seed "$addr" "$users"

for op in "$@"; do
  load=$(cut -d' ' -f1-3 /proc/loadavg)
  python3 "$here/profile/drive.py" time "$addr" "$op" "$users" "$calls" >"$work/time.json"
  # The loop runs a little longer than perf samples, so every sample sees it running.
  python3 "$here/profile/drive.py" loop "$addr" "$op" "$users" "$(python3 -c "print($secs + 1)")" &
  driver=$!
  sleep 0.5
  if ! "$perf" record -q -F 999 --call-graph dwarf,16384 -p "$server" -o "$work/perf.data" -- sleep "$secs" 2>"$work/perf.err"; then
    # The driver may be gone too, when the server died: say why perf failed all the same.
    kill $driver 2>/dev/null || true
    wait $driver 2>/dev/null || true
    echo "perf record failed (perf needs perf_event_paranoid at 2 or below; it is $(cat /proc/sys/kernel/perf_event_paranoid 2>/dev/null || echo unknown)):" >&2
    cat "$work/perf.err" >&2
    exit 1
  fi
  wait $driver
  python3 - "$work/time.json" "$users" "$load" <<'EOF'
import json, sys
t = json.load(open(sys.argv[1]))
print(f"\n## {t['op']}: median {t['median_ms']:.3f} ms, p90 {t['p90_ms']:.3f} ms "
      f"({t['n']} calls, {t['min_ms']:.3f}-{t['max_ms']:.3f} ms; {sys.argv[2]} users; load {sys.argv[3]})\n")
EOF
  if ! "$perf" script -i "$work/perf.data" -F comm,tid,ip,sym,dso 2>"$work/perf.err" | python3 "$here/profile/categorize.py" "$here/profile/categories.tsv" "$top"; then
    cat "$work/perf.err" >&2
    exit 1
  fi
done
