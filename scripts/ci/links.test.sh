#!/usr/bin/env bash
# Test for links.py against a throwaway repository of Markdown files.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0
no() { echo "FAIL: $*" >&2; fail=1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
git init -q
mkdir -p docs changelog.d
cat >docs/guide.md <<'MD'
# Guide

## Build loop

## Build loop

<a id="row-b1"></a>

## Setup (`docs/`)

Usage notes
-----------

# C#

## Closed ##
MD
cat >README.md <<'MD'
# Readme

Good: [guide](docs/guide.md), [anchor](docs/guide.md#build-loop), [second](docs/guide.md#build-loop-1),
[explicit](docs/guide.md#row-b1), [dir](docs/), [self](#readme), [root](/docs/guide.md),
[code](docs/guide.md#setup-docs) [setext](docs/guide.md#usage-notes) [sharp](docs/guide.md#c) [closed](docs/guide.md#closed),
[site](https://example.com/missing), ![img](docs/guide.md "title"), `[code](missing.md)`.

```
[fenced](missing.md)
```

[ref]: docs/guide.md#build-loop
Bad: [file](docs/missing.md) and [anchor](docs/guide.md#nope).
MD
printf -- '- Docs: [guide](docs/guide.md).\n' >changelog.d/x.added.md
printf -- '[up](../README.md)\n' >changelog.d/README.md
git add -A

out=$(python3 -I "$here/links.py") && no "broken links pass"
want="README.md:13: docs/missing.md: no such file
README.md:13: docs/guide.md#nope: no heading #nope in docs/guide.md"
[[ "$out" == "$want" ]] || no "got:
$out
want:
$want"
python3 -I "$here/links.py" docs/guide.md changelog.d/x.added.md changelog.d/README.md >/dev/null ||
  no "a fragment resolves from the root; changelog.d/README.md from its directory"

[[ $fail == 0 ]] && echo "links.py: ok"
exit $fail
