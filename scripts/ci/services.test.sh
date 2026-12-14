#!/usr/bin/env bash
# services.sh against a fake `docker`: start returns while the runs are still going, with its
# output captured (a backgrounded run that kept the step's stdout would hold the step open); wait
# passes once all are healthy, and fails by name on a failed run, an unhealthy or stopped
# container, or the deadline; tls reaches every Postgres and fails by name when ssl stays off.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
# Releasing the fakes first: a blocked `docker run` exits instead of outliving the test.
trap 'touch "$tmp/go"; sleep 0.2; rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
# `docker run` blocks until $tmp/go exists (or $tmp is gone), then exits with $tmp/rc.<name>
# (default 0). `docker inspect` prints $tmp/state.<name> (default "running healthy").
cat >"$tmp/bin/docker" <<'EOF'
#!/usr/bin/env bash
t=$FAKE_DOCKER
case $1 in
  run)
    name=$4
    echo "$*" >"$t/args.$name"
    while [[ ! -e "$t/go" ]]; do
      [[ -d "$t" ]] || exit 1
      sleep 0.05
    done
    echo "pulled $name"
    exit "$(cat "$t/rc.$name" 2>/dev/null || echo 0)"
    ;;
  inspect) cat "$t/state.${4}" 2>/dev/null || echo running healthy ;;
  rm) echo "$3" >>"$t/removed" ;;
  logs) echo "log of $2" ;;
  cp) echo "$3" >>"$t/copied" ;;
  exec)
    # The last argument: `SHOW ssl` answers $tmp/ssl.<name> (default "on").
    if [[ "${*: -1}" == "SHOW ssl" ]]; then cat "$t/ssl.$4" 2>/dev/null || echo on; fi
    ;;
esac
EOF
chmod +x "$tmp/bin/docker"
export FAKE_DOCKER=$tmp RUNNER_TEMP=$tmp PATH="$tmp/bin:$PATH"
fail() { echo "FAIL: $*" >&2; exit 1; }
svc() { "$here/services.sh" "$@"; }
reset() { rm -f "$tmp"/go "$tmp"/rc.* "$tmp"/state.* "$tmp"/args.* "$tmp"/removed "$tmp"/copied "$tmp"/ssl.*; }
# Lets the runs finish and waits until Valkey and each major given have recorded their exit code.
release() {
  touch "$tmp/go"
  local name missing
  for _ in $(seq 600); do
    missing=0
    for name in ci-valkey "${@/#/ci-postgres-}"; do [[ -f "$tmp/ci-services/$name.rc" ]] || missing=1; done
    ((missing == 0)) && return
    sleep 0.05
  done
  fail "runs did not finish"
}

# start returns, output captured, while every run is blocked. Should it wait for them, the
# watchdog releases them after 10 s (a cap, not a measurement) and the check below fails.
reset
(
  for _ in $(seq 200); do
    [[ -e "$tmp/started" || ! -d "$tmp" ]] && exit
    sleep 0.05
  done
  touch "$tmp/watchdog" "$tmp/go"
) &
out=$(svc start 15 17) || fail "start: $out"
touch "$tmp/started"
[[ ! -e "$tmp/watchdog" ]] || fail "start held the step until the runs finished"
[[ "$out" == "services.sh: starting postgres 15 17 and valkey/valkey:8" ]] || fail "start output: $out"
release
out=$(svc wait) || fail "wait: $out"
[[ "$out" == "services.sh: healthy" ]] || fail "wait output: $out"
for major in 15 17; do
  grep -q -- "-p 54$major:5432 .* pg_isready -U reseetz -h localhost .* postgres:$major\$" "$tmp/args.ci-postgres-$major" ||
    fail "postgres args: $(cat "$tmp/args.ci-postgres-$major")"
done
grep -q -- '-p 6379:6379 .* valkey/valkey:8$' "$tmp/args.ci-valkey" || fail "valkey args"
# A rerun replaces containers left from an earlier one.
[[ "$(sort "$tmp/removed" | tr '\n' ' ')" == "ci-postgres-15 ci-postgres-17 ci-valkey " ]] || fail "no rm -f before run"

# A failed run fails wait at once, with its output, before the deadline (20 s, a cap).
reset
echo 1 >"$tmp/rc.ci-valkey"
svc start 15 >/dev/null
release 15
if out=$(SERVICES_WAIT=20 svc wait 2>&1); then fail "wait passed with a failed run"; fi
grep -q 'ci-valkey failed' <<<"$out" || fail "names the failed run: $out"
grep -q 'pulled ci-valkey' <<<"$out" || fail "shows its output: $out"

# Unhealthy, or stopped before its first health check, fails at once.
reset
echo running unhealthy >"$tmp/state.ci-postgres-18"
svc start 16 18 >/dev/null
release 16 18
if out=$(SERVICES_WAIT=20 svc wait 2>&1); then fail "wait passed unhealthy"; fi
grep -q 'ci-postgres-18 unhealthy' <<<"$out" || fail "names unhealthy: $out"
reset
echo exited starting >"$tmp/state.ci-valkey"
svc start 16 >/dev/null
release 16
if out=$(SERVICES_WAIT=20 svc wait 2>&1); then fail "wait passed a stopped container"; fi
grep -q 'ci-valkey stopped' <<<"$out" || fail "names stopped: $out"

# Still starting at the deadline: fails, naming who.
reset
echo running starting >"$tmp/state.ci-postgres-18"
svc start 17 18 >/dev/null
release 17 18
if out=$(SERVICES_WAIT=0 svc wait 2>&1); then fail "wait passed while starting"; fi
grep -q 'not healthy after 0s: ci-postgres-18 (starting)$' <<<"$out" || fail "deadline message: $out"

# tls reaches every Postgres and not Valkey, and fails naming the one that keeps ssl off.
reset
mkdir "$tmp/certs"
if svc tls "$tmp/certs" 2>/dev/null; then fail "tls without a certificate"; fi
touch "$tmp/certs/cert.pem" "$tmp/certs/key.pem"
svc start 15 18 >/dev/null
release 15 18
out=$(svc tls "$tmp/certs") || fail "tls: $out"
[[ "$(sort "$tmp/copied" | tr '\n' ' ')" == "ci-postgres-15:/var/lib/postgresql/tls ci-postgres-18:/var/lib/postgresql/tls " ]] ||
  fail "tls copied: $(cat "$tmp/copied")"
echo off >"$tmp/ssl.ci-postgres-18"
# No real waits: the retries between two answers don't sleep here.
printf '#!/bin/sh\n' >"$tmp/bin/sleep"
chmod +x "$tmp/bin/sleep"
if out=$(svc tls "$tmp/certs" 2>&1); then fail "tls passed with ssl off"; fi
rm "$tmp/bin/sleep"
grep -q 'ci-postgres-18 did not turn ssl on' <<<"$out" || fail "tls names the server: $out"

# Usage errors.
if out=$(SERVICES_WAIT=2m svc wait 2>&1); then fail "wait took SERVICES_WAIT=2m"; fi
grep -q "SERVICES_WAIT is whole seconds, not '2m'" <<<"$out" || fail "SERVICES_WAIT message: $out"
rm -rf "$tmp/ci-services"
if svc wait 2>/dev/null; then fail "wait before start"; fi
if svc tls "$tmp/certs" 2>/dev/null; then fail "tls before start"; fi
if svc start 2>/dev/null; then fail "start without a major"; fi
if svc start "15 16" 2>/dev/null; then fail "start took two majors as one word"; fi
echo "services.sh: ok"
