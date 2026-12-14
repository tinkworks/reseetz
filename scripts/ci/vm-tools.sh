#!/usr/bin/env bash
# The toolchain and tools of a job in the VM pool (docs/ci.md, "Pull requests in a VM on your Mac").
# The VM comes with the versions main pins. A pull request that changes a pin installs its own.
#
#   vm-tools.sh            in a job: nothing to do unless the pins differ from the VM's
#   vm-tools.sh --stamp    when the VM is built: these pins are installed
set -euo pipefail
cd "$(dirname "$0")/../.."
stamp=${VM_TOOLS_STAMP:-$HOME/.vm-tools}
pins=$(cat rust-toolchain.toml ci/tools.txt ci/tools.sha256 | sha256sum)
if [[ "${1:-}" == --stamp ]]; then
  echo "$pins" >"$stamp"
elif [[ "$(cat "$stamp" 2>/dev/null)" != "$pins" ]]; then
  # The jobs of one run share the VM and its tools: one installs, the others wait for it.
  exec 9>"$stamp.lock"
  flock 9
  [[ "$(cat "$stamp" 2>/dev/null)" == "$pins" ]] && exit 0
  scripts/cloud-env-setup.sh --strict --no-warm
  echo "$pins" >"$stamp"
fi
