#!/usr/bin/env bash
# Test for low-disk.sh with fixed host numbers (RESEETZ_LOW_DISK_*_KB, _NPROC) and a fake target/.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0
no() { echo "FAIL: $*" >&2; fail=1; }

gib=$((1024 * 1024))
tmp=$(mktemp -d "${TMPDIR:-/tmp}/reseetz-test-low-disk.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

# ld [VAR=value]... SUBCOMMAND [ARG]: a roomy host by default; each case changes one number.
ld() {
    local vars=()
    while [[ ${1:-} == *=* ]]; do
        vars+=("$1")
        shift
    done
    env -u RESEETZ_LOW_DISK -u CARGO_BUILD_JOBS -u RESEETZ_MIN_FREE_GB -u RESEETZ_LOW_DISK_FREE_GB -u RESEETZ_LOW_DISK_RAM_GB \
        RESEETZ_LOW_DISK_FREE_KB=$((100 * gib)) RESEETZ_LOW_DISK_MEM_KB=$((16 * gib)) RESEETZ_LOW_DISK_NPROC=4 \
        CARGO_TARGET_DIR="$tmp/target" "${vars[@]}" "$here/low-disk.sh" "$@"
}
run() { ld "$@" 2>&1; }

# The mode: forced, then detected.
ld RESEETZ_LOW_DISK=1 enabled || no "RESEETZ_LOW_DISK=1 is on"
if ld RESEETZ_LOW_DISK=0 RESEETZ_LOW_DISK_MEM_KB=$gib enabled; then no "RESEETZ_LOW_DISK=0 is off on any host"; fi
if ld enabled; then no "100 GB free and 16 GB RAM is off"; fi
out=$(ld RESEETZ_LOW_DISK_FREE_KB=$((9 * gib)) status) || no "status exits 0"
grep -q '^low-disk mode: on (9.0 GB free, under 20)$' <<<"$out" || no "low disk turns it on: $out"
out=$(ld RESEETZ_LOW_DISK_MEM_KB=3984588 status)
grep -q '^low-disk mode: on (3.8 GB RAM, under 8)$' <<<"$out" || no "low RAM turns it on: $out"
if ld RESEETZ_LOW_DISK_FREE_KB=$((9 * gib)) RESEETZ_LOW_DISK_FREE_GB=5 enabled; then no "RESEETZ_LOW_DISK_FREE_GB lowers the threshold"; fi
ld RESEETZ_LOW_DISK_RAM_GB=32 enabled || no "RESEETZ_LOW_DISK_RAM_GB raises the threshold"
for bad in "RESEETZ_LOW_DISK=yes" "RESEETZ_LOW_DISK_FREE_GB=1e3" "RESEETZ_LOW_DISK_MEM_KB=-1" "CARGO_BUILD_JOBS=2;rm"; do
    set +e
    out=$(ld RESEETZ_LOW_DISK_RAM_GB=32 "$bad" env 2>&1)
    rc=$?
    set -e
    [[ $rc == 2 && $out != *export* ]] || no "$bad: want exit 2 and no exports, got $rc: $out"
done

# The settings: four exports when on, one when off.
want=$'export RESEETZ_LOW_DISK=1\nexport CARGO_INCREMENTAL=0\nexport CARGO_PROFILE_DEV_DEBUG=0\nexport CARGO_BUILD_JOBS=2'
[[ $(ld RESEETZ_LOW_DISK_MEM_KB=$((4 * gib)) env) == "$want" ]] || no "env on a 4 GiB VM: $(run RESEETZ_LOW_DISK_MEM_KB=$((4 * gib)) env)"
[[ $(ld env) == "export RESEETZ_LOW_DISK=0" ]] || no "env when off"
want=$'[build]\nincremental = false\njobs = 2\n[profile.dev]\ndebug = 0'
[[ $(ld RESEETZ_LOW_DISK_MEM_KB=$((4 * gib)) cargo-config) == "$want" ]] || no "cargo-config: $(run RESEETZ_LOW_DISK_MEM_KB=$((4 * gib)) cargo-config)"

# Build jobs: one per 1.5 GiB of RAM, between 1 and the CPU count; CARGO_BUILD_JOBS wins.
jobs() { ld RESEETZ_LOW_DISK=1 "$@" env | sed -n 's/^export CARGO_BUILD_JOBS=//p'; }
[[ $(jobs RESEETZ_LOW_DISK_MEM_KB=$((3 * gib))) == 2 ]] || no "3 GiB: 2 jobs"
[[ $(jobs RESEETZ_LOW_DISK_MEM_KB=$((gib / 2))) == 1 ]] || no "0.5 GiB: at least 1 job"
[[ $(jobs RESEETZ_LOW_DISK_MEM_KB=$((64 * gib))) == 4 ]] || no "64 GiB on 4 CPUs: 4 jobs"
[[ $(jobs CARGO_BUILD_JOBS=3) == 3 ]] || no "CARGO_BUILD_JOBS=3 wins"

# RAM in a container: the cgroup's memory limit when it is under the host's (Linux only).
if [[ -r /proc/meminfo ]]; then
    cg=$tmp/cgroup
    mkdir -p "$cg/agent" "$cg/memory/agent"
    # ram SELF-FILE: the GB of RAM status reports for a process in that cgroup.
    ram() {
        env -u RESEETZ_LOW_DISK -u RESEETZ_LOW_DISK_MEM_KB RESEETZ_LOW_DISK_FREE_KB=$((100 * gib)) RESEETZ_LOW_DISK_NPROC=4 \
            RESEETZ_LOW_DISK_CGROUP_ROOT="$cg" RESEETZ_LOW_DISK_CGROUP_SELF="$1" CARGO_TARGET_DIR="$tmp/target" \
            "$here/low-disk.sh" status | sed -n 's/^RAM: \([0-9.]*\) GB.*/\1/p'
    }
    host_ram=$(ram "$tmp/no-such-file")
    printf '0::/agent\n' >"$tmp/v2"
    printf '5:cpu,cpuacct:/agent\n4:memory:/agent\n0::/\n' >"$tmp/v1"
    echo $((gib * 1024)) >"$cg/agent/memory.max"
    echo $((gib * 1024)) >"$cg/memory/agent/memory.limit_in_bytes"
    [[ $(ram "$tmp/v2") == 1.0 ]] || no "v2 memory.max of 1 GiB: $(ram "$tmp/v2")"
    [[ $(ram "$tmp/v1") == 1.0 ]] || no "v1 limit of 1 GiB: $(ram "$tmp/v1")"
    out=$(env -u RESEETZ_LOW_DISK -u RESEETZ_LOW_DISK_MEM_KB RESEETZ_LOW_DISK_FREE_KB=$((100 * gib)) RESEETZ_LOW_DISK_CGROUP_ROOT="$cg" \
        RESEETZ_LOW_DISK_CGROUP_SELF="$tmp/v2" CARGO_TARGET_DIR="$tmp/target" "$here/low-disk.sh" status)
    grep -q '^low-disk mode: on (1.0 GB RAM, under 8)$' <<<"$out" || no "a 1 GiB cgroup turns it on: $out"
    echo max >"$cg/agent/memory.max"
    echo 9223372036854771712 >"$cg/memory/agent/memory.limit_in_bytes"
    [[ $(ram "$tmp/v2") == "$host_ram" ]] || no "v2 max is no limit"
    [[ $(ram "$tmp/v1") == "$host_ram" ]] || no "v1 sentinel is no limit"
fi

# Preflight: the message names what's free and what's needed, before any build.
if out=$(run RESEETZ_LOW_DISK_FREE_KB=$((2 * gib)) preflight); then no "2 GB free in the mode (need 3): want exit 1"; fi
[[ $out == "low-disk: 2.0 GB free, need 3 "* ]] || no "preflight message: $out"
ld RESEETZ_LOW_DISK_FREE_KB=$((4 * gib)) preflight >/dev/null || no "4 GB free in the mode is enough"
if ld RESEETZ_LOW_DISK=0 RESEETZ_LOW_DISK_FREE_KB=$((4 * gib)) preflight 2>/dev/null; then no "4 GB free outside the mode (need 6): want exit 1"; fi
ld RESEETZ_LOW_DISK_FREE_KB=$((4 * gib)) RESEETZ_MIN_FREE_GB=4 preflight >/dev/null || no "RESEETZ_MIN_FREE_GB=4"
if out=$(run preflight 200); then no "an explicit need of 200 GB, over the 100 free"; fi
[[ $out == "low-disk: 100.0 GB free, need 200 "* ]] || no "explicit need: $out"
set +e
ld preflight x >/dev/null 2>&1
rc=$?
set -e
[[ $rc == 2 ]] || no "preflight x: want exit 2, got $rc"

# Prune: incremental state of every profile and other triples' output; nothing else.
host=$({ cd / && rustc -vV; } | sed -n 's/^host: //p')
t=$tmp/target
mkdir -p "$t/debug/incremental/a" "$t/debug/.fingerprint" "$t/debug/deps" "$t/ci/incremental" \
    "$t/release/incremental" "$t/x86_64-pc-windows-msvc/debug/incremental" "$t/x86_64-pc-windows-msvc/debug/deps" \
    "$t/$host/debug/incremental" "$t/$host/debug/deps" "$t/my-own-profile/.fingerprint" \
    "$t/llvm-cov-target/debug/.fingerprint" "$t/llvm-cov-target/debug/deps"
out=$(ld prune) || no "prune exits 0: $out"
for gone in debug/incremental ci/incremental release/incremental x86_64-pc-windows-msvc "$host/debug/incremental"; do
    [[ ! -e $t/$gone ]] || no "prune leaves $gone"
done
for kept in debug/deps debug/.fingerprint "$host/debug/deps" my-own-profile llvm-cov-target/debug/deps; do
    [[ -d $t/$kept ]] || no "prune removed $kept"
done
[[ $(ld prune) == "low-disk: nothing to prune" ]] || no "a second prune finds nothing"
rm -rf "$t"
[[ $(ld prune) == "low-disk: nothing to prune (no $t)" ]] || no "prune without target/"

exit $fail
