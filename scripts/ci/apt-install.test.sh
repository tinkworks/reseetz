#!/usr/bin/env bash
# Test for apt-install.sh, against stand-ins for sudo and apt-get that record their arguments.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0
no() { echo "FAIL: $*" >&2; fail=1; }

# A lost executable bit made simee's CI fall back to the slow path without a word.
[[ -x "$here/apt-install.sh" ]] || no "apt-install.sh is not executable"

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/bin"
cat >"$tmp/bin/sudo" <<'STUB'
#!/usr/bin/env bash
exec "$@"
STUB
cat >"$tmp/bin/apt-get" <<'STUB'
#!/usr/bin/env bash
printf '%s|%s|%s\n' "${DEBIAN_FRONTEND:-}" "${NEEDRESTART_SUSPEND:-}" "$*" >>"$LOG"
# INSTALLS: exit status of each install in turn (the last repeats); UPDATE: exit status of update.
case "$*" in
  *" update") exit "${UPDATE:-0}" ;;
esac
n=$(grep -c ' install ' "$LOG")
read -ra seq <<<"${INSTALLS:-0}"
i=$((n - 1)); ((i < ${#seq[@]})) || i=$((${#seq[@]} - 1))
exit "${seq[$i]}"
STUB
chmod +x "$tmp/bin/sudo" "$tmp/bin/apt-get"
touch "$tmp/auto-update"

out=$(PATH="$tmp/bin:$PATH" LOG="$tmp/log" MAN_DB_AUTO_UPDATE="$tmp/auto-update" "$here/apt-install.sh" pkg-a pkg-b)
[[ ! -e "$tmp/auto-update" ]] || no "man-db auto-update was not removed"
[[ "$out" =~ ^apt-install:\ pkg-a\ pkg-b\ in\ [0-9]+\ s$ ]] || no "no timing line: $out"
mapfile -t calls <"$tmp/log"
[[ ${#calls[@]} -eq 1 ]] || no "first install succeeded, want only the install, got ${#calls[@]} calls"
c=${calls[0]}
[[ "$c" == noninteractive\|1\|* ]] || no "env not passed through sudo: $c"
for flag in -qq Dpkg::Use-Pty=0 Dpkg::Options::=--force-unsafe-io; do
  [[ "$c" == *"$flag"* ]] || no "missing $flag: $c"
done
[[ "$c" == *" install -y --no-install-recommends pkg-a pkg-b" ]] || no "install call: $c"

# run <installs> <update status> [packages...]: sets status and calls (the stand-in's log).
run() {
  local installs=$1 update=$2
  shift 2
  rm -f "$tmp/log"
  status=0
  PATH="$tmp/bin:$PATH" LOG="$tmp/log" INSTALLS="$installs" UPDATE="$update" MAN_DB_AUTO_UPDATE="$tmp/auto-update" \
    "$here/apt-install.sh" "${@:-pkg-a}" >/dev/null 2>&1 || status=$?
  mapfile -t calls <"$tmp/log"
}

# A failing unrelated source: update exits non-zero, but the retry install works.
run "1 0" 100
((status == 0)) || no "retry install succeeded but the script failed ($status)"
[[ ${#calls[@]} -eq 3 ]] || no "want install, update, install; got ${#calls[@]} calls"
[[ "${calls[0]}" == *" install "* && "${calls[1]}" == *" update" && "${calls[2]}" == *" install "* ]] || no "call order: ${calls[*]}"

# A package that can't be found: both installs fail, so the step fails.
run "1 1" 0
((status != 0)) || no "a package that can't be found must fail the script"
[[ ${#calls[@]} -eq 3 ]] || no "not found: want install, update, install; got ${#calls[@]} calls"

# The first install working means no update.
run "0" 100
((status == 0)) || no "first install succeeded but the script failed ($status)"
[[ ${#calls[@]} -eq 1 && "${calls[0]}" != *" update" ]] || no "update ran after a good install: ${calls[*]}"

if PATH="$tmp/bin:$PATH" LOG="$tmp/log" "$here/apt-install.sh" >/dev/null 2>&1; then no "no packages should be a usage error"; fi

((fail == 0)) && echo "apt-install.sh: ok"
exit "$fail"
