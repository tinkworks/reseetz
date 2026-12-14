#!/usr/bin/env bash
# cross-clippy.sh with a fake `rustup` and `cargo`: it installs the target, tries a failed install
# once more, and lints with the stand-in C compiler.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
no() { echo "FAIL: $*" >&2; exit 1; }
mkdir "$tmp/bin"
cat >"$tmp/bin/rustup" <<'EOF'
#!/usr/bin/env bash
echo "rustup $*" >>"$FAKE/log"
[[ ! -e "$FAKE/fail" ]] || { rm "$FAKE/fail"; exit 1; }
EOF
cat >"$tmp/bin/cargo" <<'EOF'
#!/usr/bin/env bash
echo "cargo $* CC=${CC_x86_64_pc_windows_msvc##*/} AR=${AR_x86_64_pc_windows_msvc##*/}" >>"$FAKE/log"
EOF
chmod +x "$tmp/bin"/*
export FAKE=$tmp PATH="$tmp/bin:$PATH"
cross() { "$here/cross-clippy.sh" "$@"; }
target=x86_64-pc-windows-msvc
add="rustup target add $target"
want="cargo clippy --target $target --all-targets --locked -- -D warnings CC=stub-cc.sh AR=stub-cc.sh"

cross "$target" --locked
[[ $(cat "$tmp/log") == "$add"$'\n'"$want" ]] || no "log: $(cat "$tmp/log")"
rm "$tmp/log"
touch "$tmp/fail"
cross "$target" --locked
[[ $(cat "$tmp/log") == "$add"$'\n'"$add"$'\n'"$want" ]] || no "after a failed install: $(cat "$tmp/log")"
rc=0
cross --locked 2>/dev/null || rc=$?
[[ $rc == 2 ]] || no "no target: exit $rc"
echo "cross-clippy.sh: ok"
