#!/usr/bin/env bash
# check-binstall.sh <dist> <label>: for every shipped target, render the `cargo binstall` templates
# in apps/reseetz/Cargo.toml ([package.metadata.binstall] plus its per-target overrides) with
# version=<label>, and check that dist/ holds the archive pkg-url names and that the archive holds
# the binary at bin-dir. Catches a package-cli.sh rename that would send binstall to a 404.
# MANIFEST and TARGETS (space-separated) override the defaults, for tests.
set -euo pipefail
dist="$1" label="$2"
manifest="${MANIFEST:-apps/reseetz/Cargo.toml}"
targets="${TARGETS:-x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-msvc}"

# meta <section> <key>: the string value of key in [section], empty when unset.
meta() {
  awk -v sec="[$1]" -v key="$2" '
    /^\[/ { in_sec = ($0 == sec); next }
    in_sec && $1 == key && $2 == "=" { v = $0; sub(/^[^=]*=[ ]*"/, "", v); sub(/"[ ]*$/, "", v); print v; exit }
  ' "$manifest"
}
base=package.metadata.binstall
url_t="$(meta "$base" pkg-url)" dir_t="$(meta "$base" bin-dir)"
[[ -n "$url_t" && -n "$dir_t" ]] || { echo "$manifest: no [$base] pkg-url/bin-dir" >&2; exit 1; }

# render <template>: fill binstall's placeholders for $target ({ repo } only appears before the
# file name, which is all this checks).
render() {
  local s="$1"
  s="${s//\{ version \}/$label}" s="${s//\{ target \}/$target}"
  s="${s//\{ bin \}/reseetz}" s="${s//\{ binary-ext \}/$ext}"
  printf '%s' "$s"
}

fail=0
for target in $targets; do
  url="$(meta "$base.overrides.$target" pkg-url)"; url="${url:-$url_t}"
  dir="$(meta "$base.overrides.$target" bin-dir)"; dir="${dir:-$dir_t}"
  ext=""; [[ "$target" == *windows* ]] && ext=.exe
  url="$(render "$url")" bin="$(render "$dir")"
  file="${url##*/}"
  if [[ ! -f "$dist/$file" ]]; then
    echo "$target: pkg-url names $file, which is not in $dist" >&2; fail=1; continue
  fi
  case "$file" in
    *.zip) list="$(unzip -Z1 "$dist/$file")" ;;
    *) list="$(tar -tzf "$dist/$file")" ;;
  esac
  if ! grep -qxF "$bin" <<<"$list"; then
    echo "$target: bin-dir $bin is not in $file" >&2; fail=1; continue
  fi
  echo "$target: $file → $bin"
done
exit "$fail"
