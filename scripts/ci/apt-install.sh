#!/usr/bin/env bash
# Installs Debian packages on a throwaway CI VM, fast: every workflow's apt step goes through here.
#
#   scripts/ci/apt-install.sh libxkbcommon-dev libwayland-dev
#
# No recommends, no fsync per file (the VM is discarded), no pty, no prompts, no needrestart, and
# no man-db index rebuild after the install (its trigger is most of a small install's time). Prints
# how long it took so the cost stays visible in the log.
#
# Installs with the package index the runner image came with first; only when that fails does it
# run `apt-get update` and install again. The update's exit status is ignored: an unrelated source
# that is down (the image's packages.microsoft.com) makes `update` fail while the index for the
# packages we need is fine. The second install decides the exit status, so a package that can't be
# found still fails the step.
set -euo pipefail

(($#)) || { echo "usage: apt-install.sh <package>..." >&2; exit 2; }
start=$SECONDS

sudo=(sudo)
[[ $(id -u) -eq 0 ]] && sudo=()
env=(env DEBIAN_FRONTEND=noninteractive NEEDRESTART_SUSPEND=1)
opts=(-qq -o Dpkg::Use-Pty=0 -o Dpkg::Options::=--force-unsafe-io -o Acquire::Retries=3)

# man-db rebuilds its whole index after every install while this file exists.
"${sudo[@]}" rm -f "${MAN_DB_AUTO_UPDATE:-/var/lib/man-db/auto-update}"
apt() { "${sudo[@]}" "${env[@]}" apt-get "${opts[@]}" "$@"; }
if ! apt install -y --no-install-recommends "$@"; then
  echo "apt-install: the install failed with the image's package index; updating it and trying again" >&2
  apt update || echo "apt-install: apt-get update failed (ignored; the install below decides)" >&2
  apt install -y --no-install-recommends "$@"
fi

echo "apt-install: $* in $((SECONDS - start)) s"
