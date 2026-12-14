#!/usr/bin/env bash
# cache-prune.sh against a fake `gh`: lists every page, deletes only the superseded copies (the
# newest per key group and ref stays), and deletes nothing when a page fails to list.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
# Page N prints $FAKE/page.N (missing: empty); $FAKE/fail.N makes that page fail. Each DELETE is logged.
cat >"$tmp/bin/gh" <<'EOF2'
#!/usr/bin/env bash
t=$FAKE
if [[ "$2" == -X ]]; then echo "${4##*/}" >>"$t/deleted"; exit 0; fi
page=${2##*page=}
[[ ! -e "$t/fail.$page" ]] || { echo "HTTP 502" >&2; exit 1; }
cat "$t/page.$page" 2>/dev/null || true
EOF2
chmod +x "$tmp/bin/gh"
export FAKE=$tmp PATH="$tmp/bin:$PATH" REPO=o/r
fail() { echo "FAIL: $*" >&2; exit 1; }
sha1=1111111111111111111111111111111111111111
sha2=2222222222222222222222222222222222222222
printf '%s\n' \
  "1	workspace-test-Linux-X64-$sha1	100	refs/heads/main	2026-12-13T01:00:00Z" \
  "2	workspace-lint-Linux-X64-$sha1	10	refs/heads/main	2026-12-13T01:00:00Z" >"$tmp/page.1"
printf '%s\n' \
  "3	workspace-test-Linux-X64-$sha2	100	refs/heads/main	2026-12-13T02:00:00Z" \
  "4	workspace-test-Linux-X64-$sha1	100	refs/pull/9/merge	2026-12-13T01:00:00Z" >"$tmp/page.2"

out=$("$here/cache-prune.sh") || fail "prune: $out"
[[ "$(sort "$tmp/deleted" | paste -sd,)" == 1 ]] || fail "deleted $(paste -sd, "$tmp/deleted"), want 1"
grep -q '1 superseded' <<<"$out" || fail "summary: $out"

rm -f "$tmp/deleted"
touch "$tmp/fail.2"
"$here/cache-prune.sh" >/dev/null 2>&1 && fail "a failed page passed"
[[ ! -e "$tmp/deleted" ]] || fail "deleted after a failed page: $(cat "$tmp/deleted")"
echo "cache-prune.test.sh: ok"
