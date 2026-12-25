#!/usr/bin/env bash
# mek/pull-request.js says what CI says: its plan's paths are ci-verdict.toml's, and its test filter and
# seed are ci.yml's `test` job's. All are copies, as mek reads no other file. Needs python 3.11 (tomllib).
set -euo pipefail
cd "$(dirname "$0")/../.."

python3 -I - <<'PY'
import re
import sys
import tomllib

pipeline = open("mek/pull-request.js", encoding="utf-8").read()
workflow = open(".github/workflows/ci.yml", encoding="utf-8").read()
with open("ci-verdict.toml", "rb") as file:
    verdict = tomllib.load(file)

problems = []


def one(pattern, text, what):
    found = re.findall(pattern, text, re.DOTALL)
    if len(found) != 1:
        sys.exit(f"mek-pipeline.test.sh: {len(found)} matches for {what}, expected 1")
    return found[0]


def same_paths(what, ours, theirs):
    ours = set(re.findall(r'"([^"]+)"', ours))
    for path in sorted(ours ^ set(theirs)):
        where = "mek/pull-request.js" if path in ours else "ci-verdict.toml"
        problems.append(f"{what}: `{path}` is only in {where}")


same_paths("nothing", one(r"\n  nothing: \[(.*?)\]", pipeline, "`nothing`"), verdict["nothing"])
for check in ("release", "rust"):
    ours = one(rf"\n    {check}: \{{\s*paths: \[(.*?)\]", pipeline, f"`{check}`'s paths")
    same_paths(check, ours, verdict["check"][check]["paths"])

for what, ours, theirs in (
    ("the test filter", r'withoutRelease = "([^"]+)"', r"filter=\(-E '([^']+)'\)"),
    ("PBT_SEED", r'PBT_SEED: "(\d+)"', r'PBT_SEED: "(\d+)"'),
):
    ours, theirs = one(ours, pipeline, what), one(theirs, workflow, what)
    if ours != theirs:
        problems.append(f"{what}: mek/pull-request.js has `{ours}`, ci.yml has `{theirs}`")

if problems:
    sys.exit("\n".join(problems))
PY
echo "mek-pipeline.test.sh: ok"
