#!/bin/sh
# Stand-in C compiler and archiver for check-only cross builds (scripts/cross-clippy.sh): writes
# an empty file wherever the real tool would write its output and succeeds. It understands the
# gcc/clang (`-o out`), MSVC (`-Foout`, `-out:lib`) and ar (`cq lib.a objs...`) spellings cc-rs
# uses. The result can't link; checks don't.
case "${1-}" in
  -* | /*) ar=0 ;;
  *) ar=1 ;;
esac
out=
while [ $# -gt 0 ]; do
  case "$1" in
    -out:* | /OUT:* | /out:*) out=${1#*:} ;;
    -o) out=${2-}; shift ;;
    -o*) out=${1#-o} ;;
    -Fo* | /Fo*) out=${1#?Fo} ;;
    *.a | *.lib) [ "$ar" = 1 ] && [ -z "$out" ] && out=$1 ;;
  esac
  [ $# -gt 0 ] && shift
done
[ -z "$out" ] || : >"$out"
