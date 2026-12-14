#!/usr/bin/env bash
# Low-disk, low-memory build mode for small VMs and cloud agents (4 vCPU, 4 GiB, 10 GB disk).
# See docs/development.md, "Small VMs: low-disk mode".
#
#   scripts/low-disk.sh status          the mode, why, free disk, RAM and the build job cap
#   scripts/low-disk.sh enabled         exit 0 when the mode is on, 1 when off
#   scripts/low-disk.sh env             export lines for the mode: eval "$(scripts/low-disk.sh env)"
#   scripts/low-disk.sh preflight [GB]  fail with "N GB free, need M" before a build starts
#   scripts/low-disk.sh prune           delete target/*/incremental and other triples' output
#   scripts/low-disk.sh cargo-config    the same settings as a cargo config block
#
# The mode is on when RESEETZ_LOW_DISK=1, off when RESEETZ_LOW_DISK=0, and otherwise on when the disk
# holding target/ has less than RESEETZ_LOW_DISK_FREE_GB (default 20) free or the host has less than
# RESEETZ_LOW_DISK_RAM_GB (default 8) of RAM. preflight needs RESEETZ_MIN_FREE_GB (default 3 in the mode,
# else 6) when no GB is given. RAM is the lower of the host's and the cgroup's memory limit (a
# container). Tests set RESEETZ_LOW_DISK_FREE_KB, _MEM_KB and _NPROC in place of the host's numbers,
# and RESEETZ_LOW_DISK_CGROUP_ROOT and _CGROUP_SELF for a fake cgroup tree.
set -euo pipefail
shopt -s inherit_errexit
cd "$(dirname "$0")/.."

usage() {
    sed -n '4,9p' "$0" | sed 's/^# \{0,1\}//' >&2
    exit 2
}

target=${CARGO_TARGET_DIR:-target}
gib=$((1024 * 1024)) # KiB per GiB

# Whole numbers only (GiB, KiB, a count), checked before any arithmetic.
number() {
    [[ $2 =~ ^[0-9]{1,15}$ ]] || { echo "low-disk: $1 must be a whole number, got: $2" >&2; exit 2; }
    echo "$2"
}

# KiB free on the filesystem that holds target/ (its parent while it doesn't exist yet).
free_kb() {
    if [[ -n ${RESEETZ_LOW_DISK_FREE_KB:-} ]]; then number RESEETZ_LOW_DISK_FREE_KB "$RESEETZ_LOW_DISK_FREE_KB"; return; fi
    local dir=$target
    [[ -d $dir ]] || dir=$(dirname "$dir")
    df -Pk "$dir" | awk 'NR == 2 { print $4 }'
}

# KiB of memory this process's cgroup may use (v2 memory.max, v1 memory.limit_in_bytes), or
# nothing when no limit is set or readable. A container sees the host's RAM in /proc/meminfo.
cgroup_kb() {
    local root=${RESEETZ_LOW_DISK_CGROUP_ROOT:-/sys/fs/cgroup} self=${RESEETZ_LOW_DISK_CGROUP_SELF:-/proc/self/cgroup}
    local ctl path f v min=""
    [[ -r $self ]] || return 0
    while IFS=: read -r _ ctl path; do
        case $ctl in
        "") f=$root$path/memory.max ;;
        memory | *,memory | memory,* | *,memory,*) f=$root/memory$path/memory.limit_in_bytes ;;
        *) continue ;;
        esac
        [[ -r $f ]] || continue
        v=$(<"$f")
        # "max" (v2) or a huge v1 sentinel mean no limit; 19 digits fit in bash's 64-bit math.
        [[ $v =~ ^[0-9]{1,18}$ ]] || continue
        v=$((v / 1024))
        if [[ -z $min ]] || ((v < min)); then min=$v; fi
    done <"$self"
    echo "$min"
}

# KiB of RAM: /proc/meminfo on Linux (or the cgroup's limit when lower), sysctl on macOS.
mem_kb() {
    if [[ -n ${RESEETZ_LOW_DISK_MEM_KB:-} ]]; then number RESEETZ_LOW_DISK_MEM_KB "$RESEETZ_LOW_DISK_MEM_KB"; return; fi
    local mem limit
    if [[ -r /proc/meminfo ]]; then
        mem=$(awk '/^MemTotal:/ { print $2 }' /proc/meminfo)
        limit=$(cgroup_kb)
        if [[ -n $limit ]] && ((limit < mem)); then mem=$limit; fi
        echo "$mem"
    else
        echo $(($(sysctl -n hw.memsize) / 1024))
    fi
}

cpus() {
    if [[ -n ${RESEETZ_LOW_DISK_NPROC:-} ]]; then number RESEETZ_LOW_DISK_NPROC "$RESEETZ_LOW_DISK_NPROC"; return; fi
    getconf _NPROCESSORS_ONLN
}

# "on <reason>" or "off <reason>".
mode() {
    case ${RESEETZ_LOW_DISK:-} in
    1) echo "on RESEETZ_LOW_DISK=1"; return ;;
    0) echo "off RESEETZ_LOW_DISK=0"; return ;;
    "") ;;
    *) echo "low-disk: RESEETZ_LOW_DISK must be 0 or 1, got: $RESEETZ_LOW_DISK" >&2; exit 2 ;;
    esac
    local min_free min_ram free mem
    min_free=$(number RESEETZ_LOW_DISK_FREE_GB "${RESEETZ_LOW_DISK_FREE_GB:-20}")
    min_ram=$(number RESEETZ_LOW_DISK_RAM_GB "${RESEETZ_LOW_DISK_RAM_GB:-8}")
    free=$(free_kb)
    mem=$(mem_kb)
    if ((free < min_free * gib)); then
        echo "on $(gb "$free") GB free, under $min_free"
    elif ((mem < min_ram * gib)); then
        echo "on $(gb "$mem") GB RAM, under $min_ram"
    else
        echo "off $(gb "$free") GB free, $(gb "$mem") GB RAM"
    fi
}

on() { [[ $m == on* ]]; }

# KiB as GiB with one decimal.
gb() { awk -v k="$1" 'BEGIN { printf "%.1f", k / 1048576 }'; }

# Parallel rustc and linker processes: one per 1.5 GiB of RAM (a test binary's link peaks near
# that), at least 1, at most the CPU count. An explicit CARGO_BUILD_JOBS wins.
jobs() {
    if [[ -n ${CARGO_BUILD_JOBS:-} ]]; then number CARGO_BUILD_JOBS "$CARGO_BUILD_JOBS"; return; fi
    local n c mem
    mem=$(mem_kb)
    n=$((mem * 2 / (3 * gib)))
    c=$(cpus)
    ((n <= c)) || n=$c
    ((n >= 1)) || n=1
    echo "$n"
}

# Once, at the top: a bad RESEETZ_LOW_DISK or threshold stops here, under set -e.
case ${1:-} in
status | enabled | env | cargo-config | preflight) m=$(mode) ;;
esac

case ${1:-} in
status)
    echo "low-disk mode: ${m%% *} (${m#* })"
    echo "free disk: $(gb "$(free_kb)") GB at $target"
    echo "RAM: $(gb "$(mem_kb)") GB, $(cpus) CPUs"
    if on; then
        j=$(jobs)
        echo "build jobs: $j"
    fi
    ;;
enabled) on ;;
env)
    if on; then
        j=$(jobs)
        echo "export RESEETZ_LOW_DISK=1"
        echo "export CARGO_INCREMENTAL=0"
        echo "export CARGO_PROFILE_DEV_DEBUG=0"
        echo "export CARGO_BUILD_JOBS=$j"
    else
        echo "export RESEETZ_LOW_DISK=0"
    fi
    ;;
cargo-config)
    # The same settings for every cargo command, also ones no script wraps (`cargo t`). Profiles
    # in a config file take precedence over Cargo.toml's.
    j=$(jobs)
    echo "[build]"
    echo "incremental = false"
    echo "jobs = $j"
    echo "[profile.dev]"
    echo "debug = 0"
    ;;
preflight)
    [[ $# -le 2 ]] || usage
    if [[ $# -eq 2 ]]; then
        need=$(number GB "$2")
    elif on; then
        need=$(number RESEETZ_MIN_FREE_GB "${RESEETZ_MIN_FREE_GB:-3}")
    else
        need=$(number RESEETZ_MIN_FREE_GB "${RESEETZ_MIN_FREE_GB:-6}")
    fi
    free=$(free_kb)
    if ((free < need * gib)); then
        echo "low-disk: $(gb "$free") GB free, need $need (at $target). Free space with \`scripts/low-disk.sh prune\`, then \`cargo clean\` if that isn't enough." >&2
        exit 1
    fi
    echo "low-disk: $(gb "$free") GB free, need $need"
    ;;
prune)
    [[ -d $target ]] || { echo "low-disk: nothing to prune (no $target)"; exit 0; }
    # From /, so any Rust answers: here, rustup would first download the toolchain the repository pins.
    host=$({ cd / && rustc -vV; } | sed -n 's/^host: //p')
    gone=()
    shopt -s nullglob
    # Incremental state of every profile, for the host and for each triple.
    for d in "$target"/*/incremental "$target"/*/*/incremental; do
        [[ -d $d ]] && gone+=("$d")
    done
    # Output for a target triple other than the host: what `scripts/cross-clippy.sh` leaves.
    # Only names rustc knows as triples: other tools' directories look alike
    # (`cargo llvm-cov` writes `target/llvm-cov-target`).
    triples=$(cd / && rustc --print target-list)
    for d in "$target"/*-*-*/; do
        d=${d%/}
        t=$(basename "$d")
        [[ $t != "$host" ]] && grep -qxF -- "$t" <<<"$triples" && gone+=("$d")
    done
    if [[ ${#gone[@]} -eq 0 ]]; then
        echo "low-disk: nothing to prune"
        exit 0
    fi
    before=$(free_kb)
    for d in "${gone[@]}"; do
        echo "low-disk: removing $d"
        rm -rf "$d"
    done
    echo "low-disk: $(gb "$(($(free_kb) - before))") GB freed"
    ;;
*) usage ;;
esac
