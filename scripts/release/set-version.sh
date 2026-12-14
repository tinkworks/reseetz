#!/usr/bin/env bash
# Set the release version in the current directory's manifests. Usage: set-version.sh X.Y.Z[-pre]
# Rewrites [workspace.package] version and the exact `=X.Y.Z` pins on internal path dependencies
# in Cargo.toml (crates.io resolves a published crate's internal deps by those pins).
# Called by bump.sh; checks its own work.
set -euo pipefail
new="${1:?usage: set-version.sh X.Y.Z[-pre]}"
[[ "$new" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z][0-9A-Za-z.-]*)?$ ]] || { echo "version must be X.Y.Z[-pre]" >&2; exit 2; }

perl -0pi -e 's/(\[workspace\.package\]\nversion = )"[^"]*"/${1}"'"$new"'"/' Cargo.toml
perl -pi -e 's/^(\S+ = \{ path = "[^"]+", version = )"=[^"]*"/${1}"='"$new"'"/' Cargo.toml

python3 - "$new" <<'PY'
import os, sys, tomllib
new = sys.argv[1]
ws = tomllib.load(open("Cargo.toml", "rb"))["workspace"]
errs = []
if ws["package"]["version"] != new:
    errs.append(f"workspace.package.version is {ws['package']['version']}")
for name, dep in ws.get("dependencies", {}).items():
    if isinstance(dep, dict) and "path" in dep and dep.get("version") != f"={new}":
        errs.append(f"{name}: internal dependency needs version = \"={new}\" (got {dep.get('version')!r})")
if errs:
    sys.exit("set-version.sh:\n  " + "\n  ".join(errs))
PY
