#!/usr/bin/env python3
"""Make a new single-binary Rust tool from the rust-build template.

    .claude/skills/new-tool/scaffold.py --repo OWNER/NAME --about "One sentence." DEST [--from REPO]

Clones the template's main into DEST, runs its own scripts (strip.py drops every optional
component, init.py renames), then deletes everything a small command-line tool doesn't need and
writes `files/` over what is left. Tool versions, action pins and the Rust version come from the
clone, so they are never copied here: the pinned tools in the new `ci/tools.txt` and
`ci/tools.sha256` too (releases.py `pinned`, which `releases.py pin` uses to update them later). Ends with one commit on `main` in a fresh history, and
no remote. Needs git, python3 and cargo.
"""
import argparse
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

import releases

FILES = Path(__file__).resolve().parent / "files"
TEMPLATE = "https://github.com/tinkworks/rust-build.git"
# Everything else the template has is deleted. A file here is used as the template has it.
KEEP = (
    ".shellcheckrc",
    "CLAUDE.md",
    "LICENSE-APACHE",
    "LICENSE-MIT",
    "rust-toolchain.toml",
    "rustfmt.toml",
    "scripts/ci/pinned-binary.sh",
    "scripts/ci/result.sh",
)
# The released tools a new tool's CI runs from its first commit, pinned in its ci/tools.txt.
PINNED = ("lock-rules", "repo-rules")


def run(*cmd, cwd):
    return subprocess.run(cmd, cwd=cwd, check=True, text=True, stdout=subprocess.PIPE).stdout


def replace_once(text, old, new):
    if text.count(old) != 1:
        sys.exit(f"scaffold: the template changed, expected exactly one {old!r}")
    return text.replace(old, new)


def values(dest, owner_repo, about):
    """What the {{placeholders}} in files/ stand for, read from the template."""
    manifest = (dest / "Cargo.toml").read_text()
    ci = (dest / ".github/workflows/ci.yml").read_text()
    # ci-setup's comment has no `v`: the commit that pins a release's binaries comes after the release's tag.
    pins = dict(re.findall(r"uses: ([\w./-]+)(@[0-9a-f]{40} # v?[\d.]+)", ci))
    tools = dict(re.findall(r"^([\w-]+) +(\d[\w.]*)", (dest / "ci/tools.txt").read_text(), re.M))
    sums = {name: sha for sha, name in re.findall(r"^([0-9a-f]{64}) +(\S+)", (dest / "ci/tools.sha256").read_text(), re.M)}

    def value(m):
        kind, _, name = m.group(1).partition(":")
        if kind == "action":
            return name + pins[name]
        if kind == "tool":
            return f"{name}@{tools[name]}"
        if kind == "version":
            return tools[name]
        return {
            "repo": owner_repo,
            "bin": owner_repo.split("/")[1],
            "about": about,
            "actionlint-sha256": sums[f"actionlint_{tools['actionlint']}_linux_amd64.tar.gz"],
            "msrv": tomllib.loads(manifest)["workspace"]["package"]["rust-version"],
        }[kind]

    return value


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--repo", required=True, help="owner/name; the binary is called name")
    ap.add_argument("--about", required=True, help="one sentence: the question the tool answers; plain words, no identifiers")
    ap.add_argument("--from", dest="source", default=TEMPLATE, help="template repository (default: GitHub)")
    ap.add_argument("dest", type=Path)
    a = ap.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9-]+/[a-z][a-z0-9]*(-[a-z0-9]+)*", a.repo):
        sys.exit("scaffold: --repo wants owner/name, the name in lowercase with single dashes")
    if a.dest.exists():
        sys.exit(f"scaffold: {a.dest} exists")
    if set(a.about) & set('"\\\n{}'):
        sys.exit("scaffold: --about is one line without quotes, backslashes or braces")
    dest, ident = a.dest.resolve(), a.repo.split("/")[1].replace("-", "")

    run("git", "clone", "--quiet", "--branch", "main", a.source, str(dest), cwd=".")
    commit = run("git", "rev-parse", "HEAD", cwd=dest).strip()
    fill = values(dest, a.repo, a.about)
    written = {}
    for src in sorted(p for p in FILES.rglob("*") if p.is_file()):
        rel = str(src.relative_to(FILES)).removesuffix(".in")
        # `${{ ... }}` is GitHub's, not ours.
        written[rel] = re.sub(r"(?<!\$)\{\{([\w:./-]+)\}\}", fill, src.read_text())

    # The template's own scripts first: what is kept below has no trace of the dropped parts.
    listed = run("scripts/template/strip.py", "--list", cwd=dest).splitlines()
    parts = [line for line in listed if line and line[0] != " "]
    run("scripts/template/strip.py", "--drop", ",".join(parts), "--no-cargo", cwd=dest)
    nobody = ("-c", "user.name=scaffold", "-c", "user.email=scaffold@example.invalid", "-c", "commit.gpgsign=false")
    run("git", "add", "-A", cwd=dest)
    run("git", *nobody, "commit", "--quiet", "-m", "strip", cwd=dest)
    run("scripts/template/init.py", "--name", ident, "--repo", a.repo, "--no-cargo", cwd=dest)
    txt, sums = releases.pinned((dest / "ci/tools.txt").read_text(), (dest / "ci/tools.sha256").read_text(), PINNED)
    written["ci/tools.txt"], written["ci/tools.sha256"] = txt, sums

    # Then the cut: keep the list above, delete the rest, the template's history included.
    kept = {f: (dest / f).read_text() for f in KEEP}
    for p in dest.iterdir():
        if p.is_dir() and not p.is_symlink():
            shutil.rmtree(p)
        else:
            p.unlink()
    result = kept.pop("scripts/ci/result.sh")
    result = replace_once(
        result,
        "scripts/ci/dispatch.sh ${WORKFLOW%.yml} $job <sha>",
        "gh workflow run $WORKFLOW -f job=$job -f ref=<sha>",
    )
    result = replace_once(result, " so a red main can be bisected with\n# scripts/ci/dispatch.sh.\n", " so a red main can be bisected.\n")
    written["scripts/ci-result.sh"] = result
    # One level up, and the version read from ci/tools.txt without the template's tools.sh.
    binary = kept.pop("scripts/ci/pinned-binary.sh")
    binary = replace_once(binary, "bin=$(scripts/ci/pinned-binary.sh owner/name)", "bin=$(scripts/pinned-binary.sh owner/name)")
    binary = replace_once(binary, 'cd "$(dirname "$0")/../.."', 'cd "$(dirname "$0")/.."')
    binary = replace_once(
        binary,
        'version=$(scripts/ci/tools.sh version "$name")\n',
        'version=$(awk -v n="$name" \'$1 == n { print $2 }\' ci/tools.txt)\n'
        '[[ -n "$version" ]] || { echo "$name: not in ci/tools.txt" >&2; exit 1; }\n',
    )
    written["scripts/pinned-binary.sh"] = binary
    for rel, text in {**kept, **written}.items():
        (dest / rel).parent.mkdir(parents=True, exist_ok=True)
        (dest / rel).write_text(text)
    (dest / "scripts/ci-result.sh").chmod(0o755)
    (dest / "scripts/pinned-binary.sh").chmod(0o755)

    run("cargo", "fmt", cwd=dest)
    run("cargo", "generate-lockfile", "--quiet", cwd=dest)
    run("git", "init", "--quiet", "--initial-branch", "main", cwd=dest)
    run("git", "add", "-A", cwd=dest)
    run("git", "commit", "--quiet", "-m", f"Scaffold from tinkworks/rust-build@{commit[:12]}", cwd=dest)
    count = len(run("git", "ls-files", cwd=dest).splitlines())
    print(f"{dest}: {count} files, from tinkworks/rust-build@{commit[:12]}")


if __name__ == "__main__":
    main()
