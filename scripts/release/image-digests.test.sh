#!/usr/bin/env bash
# image-digests.sh prints both architectures' sources or fails and prints nothing, and release.yml
# tags only what it prints, from digests that last as long as a run can be rerun.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
workflow=$here/../../.github/workflows/release.yml
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

amd=sha256:$(printf 'a%.0s' {1..64})
arm=sha256:$(printf 'b%.0s' {1..64})
d=$tmp/digests
# Both digests, as the image jobs write them.
both() {
  rm -rf "$d"
  mkdir "$d"
  echo "$amd" >"$d/amd64"
  echo "$arm" >"$d/arm64"
}
sources() { bash "$here/image-digests.sh" "$d" ghcr.io/o/i 2>"$tmp/err"; }
refuses() {
  local why=$1 out
  if out=$(sources); then fail "passed, want: $why"; fi
  [[ -z "$out" ]] || fail "$why: printed $out"
  grep -qF -- "$why" "$tmp/err" || fail "want '$why', got: $(cat "$tmp/err")"
}

both
[[ "$(sources)" == "ghcr.io/o/i@$amd"$'\n'"ghcr.io/o/i@$arm" ]] || fail "both digests: $(sources || cat "$tmp/err")"

for arch in amd64 arm64; do
  both
  rm "$d/$arch"
  refuses "no image digest for $arch"
  both
  : >"$d/$arch"
  refuses "the image digest for $arch isn't"
  echo null >"$d/$arch"
  refuses "the image digest for $arch isn't"
done
both
echo "$amd" >"$d/riscv64"
refuses "unknown architecture, riscv64"
# download-artifact makes no directory when no artifact matches.
rm -rf "$d"
refuses "no image digest for amd64"

# job NAME: that job's lines in release.yml.
job() { awk -v job="  $1:" '/^  [a-z]/ { on = ($0 == job) } on' "$workflow"; }
docker=$(job docker)
built=$(sed -nE 's/.*\{ arch: ([a-z0-9]+),.*/\1/p' <<<"$docker" | sort)
wanted=$(sed -n '/^arches=(/,/^)/p' "$here/image-digests.sh" | sed '1d;$d;s/ //g' | sort)
[[ -n "$built" && "$built" == "$wanted" ]] || fail "release.yml builds ($built), image-digests.sh wants ($wanted)"
# shellcheck disable=SC2016 # the workflow's own text
upload=$(grep -A8 -F 'name: digest-${{ matrix.arch }}' <<<"$docker")
grep -qxE ' +retention-days: 30' <<<"$upload" || fail "release.yml doesn't keep the image digests for 30 days"
grep -qxE ' +overwrite: true' <<<"$upload" || fail "a rerun image job can't replace its digest"
ghcr=$(job ghcr)
# shellcheck disable=SC2016 # the workflow's own text
grep -qF 'images=$(bash scripts/release/image-digests.sh digests "$IMAGE")' <<<"$ghcr" ||
  fail "release.yml doesn't take the image sources from image-digests.sh"
echo "image-digests.sh: ok"
