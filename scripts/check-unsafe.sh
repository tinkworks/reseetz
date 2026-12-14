#!/usr/bin/env bash
# Keeps `unsafe` in the boundary crates, and those under their lints (docs/unsafe-boundaries.md).
# The one list of them is `allow` of the rule `unsafe` in repo-rules.toml. Two checks:
#
#   - that rule: no `unsafe` and no `unsafe_code` opt-out outside the crates in the list;
#   - what repo-rules can't say: each crate in the list exists, uses `unsafe`, and sets the boundary
#     lints, which require a `// SAFETY:` comment per block.
#
# Compiles nothing. Needs python 3.11 (tomllib). Downloads the pinned repo-rules once
# (scripts/ci/pinned-binary.sh); REPO_RULES_DIR keeps it somewhere else.
set -euo pipefail
cd "$(dirname "$0")/.."

python3 -c 'import tomllib' 2>/dev/null || { echo "check-unsafe.sh needs python 3.11 or newer (tomllib)" >&2; exit 2; }
bin=$(PINNED_DIR=${REPO_RULES_DIR:-} scripts/ci/pinned-binary.sh tinkworks/repo-rules) || {
  rc=$?
  [[ $rc -ne 3 ]] || echo "repo-rules could not be downloaded, so \`unsafe\` was not checked: run this again" >&2
  exit "$rc"
}
status=0
"$bin" check --rule unsafe || status=$?
# 2: repo-rules.toml is broken or has no such rule, so there is no list to read.
((status < 2)) || exit "$status"

python3 -I - <<'PY' || status=1
import os
import pathlib
import re
import sys
import tomllib

LINTS = (
    ("rust", "unsafe_op_in_unsafe_fn"),
    ("clippy", "undocumented_unsafe_blocks"),
    ("clippy", "multiple_unsafe_ops_per_block"),
)


def load(path):
    with open(path, "rb") as file:
        return tomllib.load(file)


problems = []
rule = next(r for r in load("repo-rules.toml")["forbid"] if r["id"] == "unsafe")
# A project made from this one can have this script with an older rule, which read only .rs files.
if not {"**/*.rs", "**/Cargo.toml"} <= set(rule["files"]) or not re.search(rule["pattern"], 'unsafe_code = "allow"'):
    problems.append("repo-rules.toml: `unsafe` must read `**/*.rs` and `**/Cargo.toml` and match `unsafe_code`")
for entry in rule.get("allow", []):
    # One crate per entry: a wider glob, or part of a crate, has no one manifest to check.
    crate = re.fullmatch(r"([^*?\[\]{}\\]+)/\*\*", entry["files"])
    if not crate:
        problems.append(f"repo-rules.toml: `unsafe` allows `{entry['files']}`: write it as `<crate directory>/**`")
        continue
    manifest = f"{crate[1]}/Cargo.toml"
    if not os.path.isfile(manifest):
        problems.append(f"repo-rules.toml: `unsafe` allows `{entry['files']}`, but {manifest} does not exist")
        continue
    # To the rule, the opt-out in the crate's manifest is already a use of the entry.
    sources = (p.read_text(encoding="utf-8") for p in pathlib.Path(crate[1]).rglob("*.rs"))
    if not any(re.search(rule["pattern"], text.replace("unsafe_code", "")) for text in sources):
        problems.append(f"repo-rules.toml: `unsafe` allows `{entry['files']}`, which uses no `unsafe`: delete the entry")
    lints = load(manifest).get("lints", {})
    for tool, lint in LINTS:
        level = lints.get(tool, {}).get(lint)
        if isinstance(level, dict):
            # Below 0, a lint group at the default priority would override it.
            level = level.get("level") if level.get("priority", 0) >= 0 else None
        if level not in ("deny", "forbid"):
            problems.append(f'{manifest}: a boundary crate must set {lint} = "deny" in [lints.{tool}]')
if problems:
    sys.exit("\n".join(problems))
PY

if ((status)); then echo "See docs/unsafe-boundaries.md." >&2; fi
exit "$status"
