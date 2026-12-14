#!/usr/bin/env bash
# Postgres and Valkey for CI's `integration` job, started by a step rather than as job services.
# A service container starts before the job's first step, so its image pull and health checks
# delay everything after it, even on a PR that changes no Rust. Started in the background, they
# overlap the toolchain, cache restore and compile instead.
#
#   scripts/ci/services.sh start <postgres-major>...   pull and start all; returns at once
#   scripts/ci/services.sh wait                        until all are healthy
#   scripts/ci/services.sh tls <cert-dir>              turn TLS on in every Postgres
#
# One Postgres per major, side by side, so one build tests them all. Major N is container
# ci-postgres-N on port 54N (17: 5417); Valkey is ci-valkey on 6379. `start` replaces any left from
# an earlier run. Postgres is checked over TCP: the image's first-start setup server listens on
# the Unix socket only, so a TCP answer comes from the real server. `wait` fails as soon as a
# `docker run` fails or a container stops or turns unhealthy, else after SERVICES_WAIT seconds
# (default 120), naming the containers that aren't healthy. `tls` installs cert.pem and key.pem
# from <cert-dir> and reloads; it fails if a server doesn't turn ssl on.
set -euo pipefail

dir=${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ci-services
names=()

# One container: `docker run` (which pulls first), its output and exit code kept for `wait`.
launch() {
  local name=$1 rc=0
  shift
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker run -d --name "$name" "$@" >"$dir/$name.log" 2>&1 || rc=$?
  # Renamed into place: `wait` never reads a half-written code.
  echo "$rc" >"$dir/$name.rc.tmp"
  mv "$dir/$name.rc.tmp" "$dir/$name.rc"
}

start() {
  local major
  (($# > 0)) || usage
  for major in "$@"; do [[ "$major" =~ ^[0-9][0-9]$ ]] || usage; done
  rm -rf "$dir"
  mkdir -p "$dir"
  printf '%s\n' "${@/#/ci-postgres-}" >"$dir/postgres"
  # Backgrounded with every stream redirected, so the step ends now and the runs carry on.
  for major in "$@"; do
    launch "ci-postgres-$major" -p "54$major:5432" \
      -e POSTGRES_USER=reseetz -e POSTGRES_PASSWORD=reseetz -e POSTGRES_DB=reseetz \
      --health-cmd "pg_isready -U reseetz -h localhost" --health-interval 2s --health-timeout 5s --health-retries 30 \
      "postgres:$major" </dev/null >/dev/null 2>&1 &
  done
  launch ci-valkey -p 6379:6379 \
    --health-cmd "valkey-cli ping" --health-interval 2s --health-timeout 5s --health-retries 30 \
    valkey/valkey:8 </dev/null >/dev/null 2>&1 &
  echo "services.sh: starting postgres $* and valkey/valkey:8"
}

# The Postgres containers `start` launched, into `names`.
read_postgres() {
  [[ -f "$dir/postgres" ]] || { echo "services.sh: $1 before start" >&2; exit 1; }
  local name
  names=()
  while read -r name; do names+=("$name"); done <"$dir/postgres"
}

status() {
  local name=$1
  if [[ -f "$dir/$name.rc" && "$(cat "$dir/$name.rc")" != 0 ]]; then
    echo failed
  elif [[ -f "$dir/$name.rc" ]]; then
    # A container that stopped before its first health check still reads "starting": go by state.
    local out state health
    out=$(docker inspect -f '{{.State.Status}} {{.State.Health.Status}}' "$name" 2>/dev/null) || out=missing
    read -r state health <<<"$out"
    case $state in
      running) echo "$health" ;;
      created | missing) echo "$state" ;;
      *) echo stopped ;;
    esac
  else
    echo pulling
  fi
}

wait_healthy() {
  read_postgres wait
  names+=(ci-valkey)
  local limit=${SERVICES_WAIT:-120} name st pending
  [[ "$limit" =~ ^[0-9]+$ ]] || { echo "services.sh: SERVICES_WAIT is whole seconds, not '$limit'" >&2; exit 2; }
  local deadline=$((SECONDS + limit))
  while :; do
    pending=()
    for name in "${names[@]}"; do
      st=$(status "$name")
      case $st in
        healthy) ;;
        failed | unhealthy | stopped)
          echo "services.sh: $name $st" >&2
          cat "$dir/$name.log" >&2
          docker logs "$name" 2>&1 | tail -20 >&2 || true
          exit 1
          ;;
        *) pending+=("$name ($st)") ;;
      esac
    done
    ((${#pending[@]} == 0)) && { echo "services.sh: healthy"; return; }
    if ((SECONDS >= deadline)); then
      echo "services.sh: not healthy after ${limit}s: ${pending[*]}" >&2
      for name in "${names[@]}"; do docker logs "$name" 2>&1 | tail -20 >&2 || true; done
      exit 1
    fi
    sleep 0.5
  done
}

tls() {
  local certs=${1:-} name
  [[ -f "$certs/cert.pem" && -f "$certs/key.pem" ]] || { echo "services.sh: no cert.pem and key.pem in '$certs'" >&2; exit 2; }
  read_postgres tls
  for name in "${names[@]}"; do
    docker cp "$certs/." "$name:/var/lib/postgresql/tls"
    docker exec -u root "$name" sh -c 'chown -R postgres:postgres /var/lib/postgresql/tls && chmod 600 /var/lib/postgresql/tls/key.pem'
    docker exec -u postgres "$name" psql -U reseetz -d reseetz \
      -c "ALTER SYSTEM SET ssl_cert_file = '/var/lib/postgresql/tls/cert.pem'" \
      -c "ALTER SYSTEM SET ssl_key_file = '/var/lib/postgresql/tls/key.pem'" \
      -c "ALTER SYSTEM SET ssl = on" \
      -c "SELECT pg_reload_conf()" >/dev/null
  done
  for name in "${names[@]}"; do tls_on "$name"; done
}

# The reload is asynchronous: asks until the server says ssl is on, for 10 s.
tls_on() {
  local name=$1
  for _ in $(seq 20); do
    [[ "$(docker exec -u postgres "$name" psql -U reseetz -d reseetz -Atc 'SHOW ssl')" == on ]] && return
    sleep 0.5
  done
  echo "services.sh: $name did not turn ssl on" >&2
  docker logs "$name" 2>&1 | tail -20 >&2 || true
  exit 1
}

usage() {
  echo "usage: services.sh start <postgres-major>... | wait | tls <cert-dir>" >&2
  exit 2
}

case ${1:-} in
  start) shift; start "$@" ;;
  wait) wait_healthy ;;
  tls) tls "${2:-}" ;;
  *) usage ;;
esac
