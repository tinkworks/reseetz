#!/usr/bin/env bash
# Root's half of the base VM: system packages, the unprivileged `runner` account that jobs run as,
# the GitHub runner, and a firewall between that account and the Mac. Run by scripts/ci/vm.py.
#
#   provision.sh <repository> <login>     whose pull requests the jobs may come from
set -euo pipefail
repo=$1 login=$2
runner_version=2.339.0
runner_sha256=e129f0ffb318df105d5bfe077981e1e064fda500be5e9f115574f490d0e21429

export DEBIAN_FRONTEND=noninteractive
apt-get update -q
# What GitHub's image has and the fast checks use. Java is for TLC; gh and jq are for the CI plan and explain jobs.
apt-get install -y -q --no-install-recommends build-essential pkg-config git curl ca-certificates \
  xz-utils unzip zstd jq gh nftables openjdk-21-jre-headless
# Nothing may wake up and compete with a job, or change the image under it.
systemctl disable --now unattended-upgrades apt-daily.timer apt-daily-upgrade.timer man-db.timer 2>/dev/null || true
apt-get purge -y -q snapd >/dev/null

# No sudo, no docker, no password: a job can't become root, so it can't lift the firewall below.
id runner >/dev/null 2>&1 || useradd --create-home --shell /bin/bash runner

tar=/opt/runner.tar.gz
curl --proto '=https' --tlsv1.2 -fsSL --retry 3 -o "$tar" \
  "https://github.com/actions/runner/releases/download/v$runner_version/actions-runner-linux-arm64-$runner_version.tar.gz"
echo "$runner_sha256  $tar" | sha256sum -c -
rm -rf /opt/runner && mkdir /opt/runner && tar -xzf "$tar" -C /opt/runner && rm "$tar"
/opt/runner/bin/installdependencies.sh >/dev/null
chown -R root:root /opt/runner

# Jobs reach the internet, never the Mac (Lima's gateway forwards to its localhost) or its
# networks. Names resolve through systemd-resolved, which runs as another user. IPv6 is refused
# whole: the Mac's own address there can be a global one, which no list of private ranges has. The
# counter shows that it was this rule that refused, not a missing route (`vm.py check`). The kernel's own
# packets have no account, so these rules refuse them too: nobody here finds an IPv6 neighbor.
cat >/etc/nftables.conf <<'N'
flush ruleset
table inet jobs {
  chain output {
    type filter hook output priority 0; policy accept;
    meta skuid != runner accept
    oifname "lo" accept
    meta nfproto ipv6 counter reject
    ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/4, 240.0.0.0/4 } reject
  }
}
N
systemctl enable nftables
systemctl restart nftables

install -d -m 755 /usr/local/lib/ci-vm

# A second check, inside the VM, before a job's first step (the runner needs the .sh to run it). On a
# job that isn't this login's pull request from a branch of this repository, it kills everything that
# runs as `runner`: after a hook that only fails, steps with `if: always()` still run. A job can get
# around it (docs/ci.md), so vm.py's check before it registers a runner is the one that counts.
cat >/usr/local/lib/ci-vm/job-started.sh <<H
#!/bin/bash
set -euo pipefail
/usr/bin/jq -e --arg repo '$repo' --arg login '$login' '
  .repository.full_name == \$repo and .pull_request.head.repo.full_name == \$repo
  and .pull_request.user.login == \$login and .sender.login == \$login' "\$GITHUB_EVENT_PATH" >/dev/null ||
  { echo "::error title=VM pool::this VM only runs pull requests by $login from $repo"; kill -KILL -1; exit 1; }
H

# Starts a runner per job. Reads "<job> <just-in-time config>" lines, so no config is in an argument
# of a command on the Mac.
cat >/usr/local/lib/ci-vm/start-jobs <<'H'
#!/bin/bash
set -euo pipefail
export PATH="/home/runner/.cargo/bin:/home/runner/.local/bin:/usr/local/bin:/usr/bin:/bin"
export ACTIONS_RUNNER_HOOK_JOB_STARTED=/usr/local/lib/ci-vm/job-started.sh
while read -r job config; do
  cd "/home/runner/$job"
  setsid ./run.sh --jitconfig "$config" >"/home/runner/$job.log" 2>&1 </dev/null &
done
H
chmod 755 /usr/local/lib/ci-vm/*
