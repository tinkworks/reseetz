#!/usr/bin/env bash
# workspace-cache.sh on a scratch repository with a fake `cargo metadata`: pack takes the members'
# artifacts only, in every profile directory, with sub-second mtimes; unpack dates unchanged files
# old and leaves changed, edited and new ones at the checkout's time, and extracts nothing when a
# manifest, the lockfile, .cargo/ or the toolchain changed.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
cat >"$tmp/bin/cargo" <<'EOF'
#!/usr/bin/env bash
[[ "$1" == metadata ]] || exit 1
echo '{"packages":[{"name":"demo-core","targets":[{"name":"demo_core"}]},{"name":"demo","targets":[{"name":"demo"},{"name":"e2e"}]}]}'
EOF
chmod +x "$tmp/bin/cargo"
export PATH="$tmp/bin:$PATH"
unset CARGO_TARGET_DIR
fail() { echo "FAIL: $*" >&2; exit 1; }
ws() { "$here/workspace-cache.sh" "$@"; }
h=0123456789abcdef
mtime() { stat -c %Y "$1"; }

repo=$tmp/repo
mkdir -p "$repo/src" "$repo/.cargo"
cd "$repo"
git init -q
git config user.email t@example.com
git config user.name t
echo a >src/a.rs
echo b >src/b.rs
echo c >src/c.rs
echo '[package]' >Cargo.toml
echo '[build]' >.cargo/config.toml
echo /target >.gitignore
git add -A
git commit -qm one

# Members' artifacts in target/ci and target/<triple>/ci; a dependency's next to them.
for p in target/ci target/x86_64-pc-windows-msvc/ci; do
  mkdir -p "$p/.fingerprint/demo-core-$h" "$p/.fingerprint/demo-$h" "$p/.fingerprint/rand-$h" \
    "$p/build/demo-core-$h" "$p/deps"
  touch "$p/.fingerprint/demo-core-$h/lib-demo_core" "$p/.fingerprint/rand-$h/lib-rand" \
    "$p/deps/libdemo_core-$h.rlib" "$p/deps/libdemo_core-$h.rmeta" "$p/deps/demo_core-$h.d" \
    "$p/deps/demo-$h" "$p/deps/e2e-$h" "$p/deps/librand-$h.rlib" "$p/deps/demo_corex-$h"
done
touch -d '2026-01-02 03:04:05.678' "target/ci/deps/libdemo_core-$h.rlib"

# pack: members only, both profile directories; no artifacts at all fails.
ws pack "$tmp/entry" >/dev/null || fail "pack"
list=$(tar -tf "$tmp/entry/ws.tar")
for f in ci/deps/libdemo_core-$h.rlib ci/deps/demo_core-$h.d ci/deps/demo-$h ci/deps/e2e-$h \
  ci/.fingerprint/demo-core-$h/lib-demo_core ci/build/demo-core-$h/ x86_64-pc-windows-msvc/ci/deps/demo-$h; do
  grep -qxF "./$f" <<<"$list" || fail "pack left out $f"
done
grep -qE 'rand|demo_corex' <<<"$list" && fail "pack took a dependency's artifacts: $list"
[[ -s "$tmp/entry/files" ]] || fail "pack wrote no file list"
empty=$tmp/empty
mkdir -p "$empty/target"
(cd "$empty" && git init -q && ! "$here/workspace-cache.sh" pack "$tmp/none" 2>/dev/null) || fail "pack with no artifacts passed"

# unpack with no entry: nothing to do, exit 0.
ws unpack "$tmp/none" | grep -q 'no entry' || fail "unpack without an entry"

# A later checkout: b.rs changed and committed, c.rs edited in the worktree, d.rs new. Every file
# has the checkout's time, and the artifacts are gone (the dependencies' entry doesn't keep them).
echo b2 >src/b.rs
echo d >src/d.rs
git add -A
git commit -qm two
echo c2 >src/c.rs
rm -rf target
git ls-files -z | xargs -0 touch
out=$(ws unpack "$tmp/entry") || fail "unpack: $out"
[[ -f "target/ci/deps/libdemo_core-$h.rlib" ]] || fail "unpack extracted nothing"
[[ $(stat -c %y "target/ci/deps/libdemo_core-$h.rlib") == *05.678* ]] || fail "sub-second mtime lost"
[[ $(mtime src/a.rs) -eq 946684800 && $(mtime Cargo.toml) -eq 946684800 ]] || fail "unchanged files not dated old"
for f in src/b.rs src/c.rs src/d.rs; do
  [[ $(mtime "$f") -gt 946684800 ]] || fail "$f was dated old though it changed"
done

# A manifest, the lockfile, .cargo/ or the toolchain changed: nothing extracted, nothing dated.
# Each on its own, from commit two.
two=$(git rev-parse HEAD)
for f in Cargo.toml crates/x/Cargo.toml Cargo.lock .cargo/config.toml rust-toolchain.toml; do
  git checkout -q -f --detach "$two"
  mkdir -p "$(dirname "$f")"
  echo changed >>"$f"
  git add -A
  git commit -qm "change $f"
  rm -rf target
  git ls-files -z | xargs -0 touch
  out=$(ws unpack "$tmp/entry") || fail "unpack after $f: $out"
  grep -q 'builds in full' <<<"$out" || fail "no fallback after $f changed: $out"
  [[ ! -e target ]] || fail "extracted after $f changed"
  [[ $(mtime src/a.rs) -gt 946684800 ]] || fail "dated files after $f changed"
done

# trim: the dependencies' artifacts stay, in both profile directories. The members', what is in a
# profile directory beside them, and what tests, docs and tools wrote go, a symlink out of target/ too.
rm -rf target
for p in target/ci target/x86_64-pc-windows-msvc/ci; do
  mkdir -p "$p/.fingerprint/demo-$h" "$p/.fingerprint/rand-$h" "$p/build/rand-$h/out" "$p/deps" "$p/examples"
  touch "$p/.fingerprint/rand-$h/lib-rand" "$p/build/rand-$h/out/gen.rs" "$p/deps/librand-$h.rlib" "$p/deps/demo-$h" "$p/demo"
done
mkdir -p target/tmp target/doc/demo target/nextest/ci
ln -s / target/tmp/out
touch target/CACHEDIR.TAG target/.rustc_info.json target/nextest/ci/junit.xml
ws trim >/dev/null || fail "trim"
left=$(find target -mindepth 1 ! -type d | LC_ALL=C sort)
want=$(LC_ALL=C sort <<EOF
target/.rustc_info.json
target/CACHEDIR.TAG
$(for p in target/ci target/x86_64-pc-windows-msvc/ci; do
  printf '%s\n' "$p/.fingerprint/rand-$h/lib-rand" "$p/build/rand-$h/out/gen.rs" "$p/deps/librand-$h.rlib"
done)
EOF
)
[[ "$left" == "$want" ]] || fail "trim left: $left"
[[ ! -e target/doc && ! -e target/nextest && ! -e target/ci/examples && ! -e "target/ci/.fingerprint/demo-$h" ]] \
  || fail "trim left a directory"
(PATH=$tmp/broken:$PATH; mkdir -p "$tmp/broken"; printf '#!/bin/sh\nexit 1\n' >"$tmp/broken/cargo"; chmod +x "$tmp/broken/cargo"
  ! ws trim >/dev/null 2>&1) || fail "trim passed though cargo metadata failed"
rm -rf target
ws trim || fail "trim without a target/"
ws trim x 2>/dev/null && fail "trim took a directory"

ws bogus x 2>/dev/null && fail "bad mode accepted"
echo "workspace-cache.test.sh: ok"
