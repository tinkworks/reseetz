#!/usr/bin/env python3
"""One way to release, and one set of pinned tools, in every tool made from this template.

    .claude/skills/new-tool/releases.py add DIR          # write the release files into a tool
    .claude/skills/new-tool/releases.py check [REPO...]  # compare the tools' main with the files here
    .claude/skills/new-tool/releases.py pin DIR          # copy this template's pins into a tool's ci/
    .claude/skills/new-tool/releases.py table            # which of the tools each repository uses

`release/` holds RELEASING.md and the release workflow. `add` fills in this template's action pins.
`check` ignores pins, which Dependabot raises in each repository on its own, and lists every file that
differs; it needs `gh`. Without REPO it looks at the tools in TOOLS.

This template's `ci/tools.txt` and `ci/tools.sha256` are the one place a tool's version and SHA-256s are
pinned. `pin` rewrites a tool's own `ci/tools.txt` and `ci/tools.sha256` from them, for the tools its
`ci/tools.txt` names, so a bump is one change here, copied out. `table` reads every repository's main
(`ci/tools.txt`, workflows, actions) with `gh` and prints, for each, the tools it uses, at which version
against the latest release, and the ones it doesn't use yet.
"""
import concurrent.futures
import difflib
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
RELEASE = Path(__file__).resolve().parent / "release"
FILES = {"RELEASING.md": "RELEASING.md", "release.yml": ".github/workflows/release.yml"}
# Every tool with releases.
TOOLS = (
    "tinkworks/ci-setup",
    "tinkworks/ci-verdict",
    "tinkworks/lock-rules",
    "tinkworks/one-unit",
    "tinkworks/release-plan",
    "tinkworks/repo-rules",
)
PIN = r"@[0-9a-f]{40} # v[\d.]+"
# The template, the first row of `table`.
TEMPLATE = "tinkworks/rust-build"
# What a tool's pinned files say about themselves. No name of the template: a tool keeps none.
PINNED_HEADER = """\
# Pinned tools, copied from the template's ci/tools.txt and ci/tools.sha256 by the new-tool skill's
# `releases.py pin`: bump them there and copy them out, never here. Read by scripts/pinned-binary.sh.
"""


def pins():
    text = "".join(p.read_text() for p in sorted((ROOT / ".github/workflows").glob("*.yml")))
    return dict(re.findall(rf"uses: ([\w./-]+)({PIN})", text))


def add(dest):
    if not (dest / "Cargo.toml").is_file():
        sys.exit(f"releases: {dest} isn't a tool: no Cargo.toml")
    known = pins()
    for src, rel in FILES.items():
        text = re.sub(r"\{\{action:([\w./-]+)\}\}", lambda m: m[1] + known[m[1]], (RELEASE / src).read_text())
        (dest / rel).parent.mkdir(parents=True, exist_ok=True)
        (dest / rel).write_text(text)
        print(f"wrote {dest / rel}")


def on_main(repo, path):
    """The file on the repository's main, or None if it has none. Any other failure ends the check."""
    r = subprocess.run(
        ["gh", "api", "-H", "Accept: application/vnd.github.raw", f"repos/{repo}/contents/{path}?ref=main"],
        stdin=subprocess.DEVNULL, capture_output=True, text=True,
    )
    if r.returncode == 0:
        return r.stdout
    if "HTTP 404" in r.stderr:
        return None
    sys.exit(f"releases: can't read {path} in {repo}: {r.stderr.strip()}")


def check(repos):
    different = False
    for repo in repos:
        for src, path in FILES.items():
            want = re.sub(r"\{\{action:([\w./-]+)\}\}", r"\1", (RELEASE / src).read_text())
            got = on_main(repo, path)
            have = None if got is None else re.sub(PIN, "", got)
            if have == want:
                continue
            different = True
            print(f"{repo}: {path} {'is missing' if have is None else 'differs'}")
            if have is not None:
                sys.stdout.writelines(difflib.unified_diff(
                    want.splitlines(True), have.splitlines(True), "the template's", f"{repo}'s", n=1))
    if different:
        sys.exit(1)
    print(f"releases: {len(repos)} tools release the same way")


def pinned(tools_txt, tools_sha256, names):
    """A tool's ci/tools.txt and ci/tools.sha256 for `names`, from the template's two files."""
    lines = {}
    for line in tools_txt.splitlines():
        if line.split()[:1] and line[0] != "#":
            lines.setdefault(line.split()[0], line)
    missing = sorted(set(names) - set(lines))
    if missing:
        sys.exit(f"releases: the template's ci/tools.txt pins no {', '.join(missing)}")
    txt = PINNED_HEADER + "".join(lines[n] + "\n" for n in sorted(names))
    sums = []
    for name in sorted(names):
        version = lines[name].split()[1]
        found = [
            line for line in tools_sha256.splitlines()
            if re.fullmatch(rf"[0-9a-f]{{64}} +{re.escape(name)}-[\w-]+-v{re.escape(version)}\.tar\.gz", line)
        ]
        if not found:
            sys.exit(f"releases: the template's ci/tools.sha256 has no archive of {name} {version}")
        sums += found
    return txt, PINNED_HEADER + "".join(line + "\n" for line in sums)


def pin(dest):
    have = dest / "ci/tools.txt"
    if not have.is_file():
        sys.exit(f"releases: {dest} pins nothing: no ci/tools.txt")
    names = [line.split()[0] for line in have.read_text().splitlines() if line.split()[:1] and line[0] != "#"]
    txt, sums = pinned((ROOT / "ci/tools.txt").read_text(), (ROOT / "ci/tools.sha256").read_text(), names)
    for rel, text in {"ci/tools.txt": txt, "ci/tools.sha256": sums}.items():
        (dest / rel).write_text(text)
        print(f"wrote {dest / rel}")


def tool_name(repo):
    return repo.split("/")[1]


def uses(texts, tool):
    """The versions of `tool` that a repository's files pin: `1.2.3`, or `commit abc1234` for an action
    pinned to a commit with no version beside it."""
    t = re.escape(tool)
    found = set()
    for text in texts:
        # A ci/tools.txt line.
        found.update(re.findall(rf"^{t}\s+v?(\d+\.\d+\.\d+)\b", text, re.M))
        # `name version sha256`: a list in a workflow, or an install script's arguments.
        found.update(re.findall(rf"(?<![\w-]){t}\s+v?(\d+\.\d+\.\d+)\s+[0-9a-f]{{64}}\b", text))
        # A release archive: a download URL, a ci/tools.sha256 line.
        found.update(re.findall(rf"(?<![\w-]){t}-[\w-]+-v(\d+\.\d+\.\d+)\.tar\.gz", text))
        # An action: `uses: owner/tool[/path]@sha # v1.2.3`.
        for sha, version in re.findall(rf"uses:\s*[\w-]+/{t}(?:/[\w./-]+)?@([0-9a-f]{{7,40}})(?:\s*#\s*v?(\d+\.\d+\.\d+)\b)?", text):
            found.add(version or f"commit {sha[:7]}")
    return found


def key(version):
    return tuple(int(x) for x in version.split("."))


def cell(tool, versions, latest):
    """`tool 1.2.3`, with what is newer, if anything."""
    numbered = sorted((v for v in versions if not v.startswith("commit")), key=key)
    shown = "/".join(numbered + sorted(v for v in versions if v.startswith("commit")))
    if latest is None:
        return f"{tool} {shown} (no release)"
    behind = (not numbered) or key(numbered[0]) < key(latest)
    return f"{tool} {shown} (latest {latest})" if behind else f"{tool} {shown}"


def table(files, latest):
    """The Markdown table: `files` maps each repository to the text of its files, `latest` each tool to
    its latest release (or None). A tool's own repository isn't asked whether it uses itself."""
    tools = [tool_name(r) for r in TOOLS]
    out = ["| | Uses | Doesn't use yet |", "| --- | --- | --- |"]
    for repo, texts in files.items():
        name = tool_name(repo)
        used, unused = [], []
        for tool in tools:
            if tool == name:
                continue
            versions = uses(texts, tool)
            if versions:
                used.append(cell(tool, versions, latest.get(tool)))
            else:
                unused.append(tool)
        out.append(f"| {name} | {', '.join(used) or 'none'} | {', '.join(unused) or 'none'} |")
    return "\n".join(out) + "\n"


def gh(*args):
    r = subprocess.run(["gh", "api", *args], stdin=subprocess.DEVNULL, capture_output=True, text=True)
    if r.returncode == 0:
        return r.stdout
    if "HTTP 404" in r.stderr:
        return None
    sys.exit(f"releases: gh api {' '.join(args)}: {r.stderr.strip()}")


# The files that pin tools: ci/tools.txt, workflows, and actions.
PINS_IN = re.compile(r"ci/tools\.txt|\.github/workflows/[^/]+\.ya?ml|\.github/actions/.+/action\.ya?ml")


def read_repo(repo, api=None):
    """The text of every file on the default branch that may pin a tool. A repository it can't read
    (renamed, misspelled, private) is an error, never a row that uses nothing."""
    api = api or gh
    tree = api(f"repos/{repo}/git/trees/HEAD?recursive=1", "--jq", ".tree[].path")
    if tree is None:
        sys.exit(f"releases: can't read {repo} (HTTP 404: renamed, misspelled or private?)")
    paths = [p for p in tree.splitlines() if PINS_IN.fullmatch(p)]
    texts = []
    for p in paths:
        text = api("-H", "Accept: application/vnd.github.raw", f"repos/{repo}/contents/{p}")
        if text is None:
            sys.exit(f"releases: can't read {repo}/{p} (HTTP 404)")
        texts.append(text)
    return texts


def latest_release(repo):
    tag = gh(f"repos/{repo}/releases/latest", "--jq", ".tag_name")
    return tag.strip().removeprefix("v") if tag else None


def print_table():
    repos = (TEMPLATE, *TOOLS)
    with concurrent.futures.ThreadPoolExecutor(8) as pool:
        files = dict(zip(repos, pool.map(read_repo, repos)))
        latest = dict(zip(map(tool_name, TOOLS), pool.map(latest_release, TOOLS)))
    sys.stdout.write(table(files, latest))


def main():
    match sys.argv[1:]:
        case ["add", dest]:
            add(Path(dest))
        case ["check", *repos]:
            check(repos or TOOLS)
        case ["pin", dest]:
            pin(Path(dest))
        case ["table"]:
            print_table()
        case _:
            sys.exit(__doc__)


if __name__ == "__main__":
    main()
