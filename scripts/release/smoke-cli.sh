#!/usr/bin/env bash
# smoke-cli.sh <dist> <label> <version> <target>: verify, extract and exercise one reseetz archive.
# Runs under bash on Linux, macOS, Windows (Git Bash) and Alpine, with the repository's
# docs/receipt-examples beside scripts/. reseetz ships no sidecar files: an archive that gains one must
# add it to package-cli.sh and exercise it here.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
dist="$1" label="$2" version="$3" target="$4"
name="reseetz-${label}-${target}"
case "$target" in
  *windows*) archive="$name.zip" exe=reseetz.exe ;;
  *) archive="$name.tar.gz" exe=reseetz ;;
esac
sum() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
(cd "$dist" && grep "  ${archive}\$" SHA256SUMS | sum -c -)

work="$(mktemp -d)"
pids=()
cleanup() {
  local p
  for p in ${pids[@]+"${pids[@]}"}; do kill "$p" 2>/dev/null || true; done
  cd / && rm -rf "$work"
}
trap cleanup EXIT
case "$archive" in
  *.zip) 7z x -bso0 -o"$work" "$dist/$archive" ;;
  *) tar -xzf "$dist/$archive" -C "$work" ;;
esac
cli="$work/$name/$exe"
# Run from the unpacked archive, as a user would: nothing resolves against the source checkout.
cd "$work"
# Nothing of the host's: no key, no receipts, no settings.
unset RESEETZ_LISTEN RESEETZ_UPSTREAM RESEETZ_KEY_FILE RESEETZ_RECEIPT_DIR RESEETZ_LOG_FORMAT RUST_LOG OTEL_EXPORTER_OTLP_ENDPOINT

fail() { echo "smoke: $1" >&2; exit 1; }

got="$("$cli" --version | tr -d '\r')"
[[ "$got" == "reseetz $version" ]] || fail "reseetz --version printed '$got', expected 'reseetz $version'"

# verify: a golden receipt passes, and the same receipt with its last byte changed doesn't.
hex="$(tr -d ' \r\n' < "$root/docs/receipt-examples/complete-exchange.hex")"
unhex() { local h="$1" out='' i; for ((i = 0; i < ${#h}; i += 2)); do out+="\\x${h:i:2}"; done; printf '%b' "$out"; }
unhex "$hex" > good.receipt
last=00; [[ "${hex: -2}" == 00 ]] && last=01
unhex "${hex:0:${#hex}-2}$last" > bad.receipt
"$cli" verify good.receipt
if "$cli" verify bad.receipt; then fail "a changed receipt verified"; fi

# The signing key and the proxy need Unix file modes: elsewhere they refuse and write nothing.
if [[ "$target" == *windows* ]]; then
  if "$cli" key new --file keys/key.pk8 2> key.log; then fail "key new made a key it can't protect"; fi
  grep -q 'not supported on this platform' key.log || { cat key.log >&2; fail "key new failed for another reason"; }
  [[ ! -e keys/key.pk8 ]] || fail "key new left a file"
  echo "smoke OK: $archive"
  exit 0
fi

public="$("$cli" key new --file keys/key.pk8)"
[[ "$("$cli" key show --file keys/key.pk8)" == "$public" ]] || fail "key show and key new disagree"

# start_proxy <name> <upstream>: runs it on a free port and sets `addr` to where it listens.
start_proxy() {
  "$cli" --log-format json proxy --listen 127.0.0.1:0 --upstream "$2" --key-file keys/key.pk8 \
    --receipt-dir "$1-receipts" 2> "$1.log" & pids+=($!)
  local _
  for _ in $(seq 1 100); do
    addr="$(sed -n 's/.*"addr":"\([0-9.:]*\)".*/\1/p' "$1.log")"
    [[ -z "$addr" ]] || return 0
    sleep 0.1
  done
  cat "$1.log" >&2; fail "the $1 proxy never listened"
}
# The provider is a second proxy whose own upstream refuses connections: it answers 502 with an
# Anthropic error, which the first one passes on, captures and signs.
start_proxy provider http://127.0.0.1:1
start_proxy agent "http://$addr"

body='{"model":"claude-sonnet-4-5","max_tokens":1,"messages":[{"role":"user","content":"Say hi."}]}'
exec 3<> "/dev/tcp/${addr%:*}/${addr##*:}"
printf 'POST /v1/messages HTTP/1.1\r\nhost: %s\r\ncontent-type: application/json\r\ncontent-length: %s\r\nconnection: close\r\n\r\n%s' \
  "$addr" "${#body}" "$body" >&3
response="$(cat <&3)"
exec 3>&-
[[ "$response" == "HTTP/1.1 502"* && "$response" == *api_error* ]] || { cat agent.log >&2; fail "unexpected answer: $response"; }

# SIGTERM drains and exits 0; by then the receipt is written.
for p in "${pids[@]}"; do kill -TERM "$p"; done
for p in "${pids[@]}"; do wait "$p" || fail "a proxy exited with $? after SIGTERM"; done
pids=()
"$cli" verify --chain agent-receipts
receipts=(agent-receipts/*.receipt)
verified="$("$cli" verify "${receipts[0]}")"
[[ "$verified" == *"signer: $public"* && "$verified" == *"status: 502"* ]] || fail "not this exchange signed with this key: $verified"
echo "smoke OK: $archive"
