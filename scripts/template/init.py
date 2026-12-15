#!/usr/bin/env python3
"""Rename this template to your project: crate prefix, binary, repository and owner.

    scripts/template/init.py --name acme [--bin acme] --repo you/acme-tools [--dry-run] [--strict]
        [--no-cargo] [--license fsl|mit|apache|dual]
    scripts/template/init.py --filter --name acme [--bin acme] --repo you/acme-tools < in > out

--name is the crate prefix (rb-core -> acme-core, rb_core:: -> acme_core::, RB_* -> ACME_*).
--bin is the CLI binary and its package (rb -> acme; default: --name). --repo is owner/name on
GitHub (tinkworks/rust-build, the image, the Homebrew tap, CODEOWNERS, the advisory link).

Rewrites every tracked text file and renames tracked paths (crates/rb-core -> crates/acme-core,
apps/rb -> apps/acme), then lists anything that still names the template. Refuses a dirty tree, so
`git diff` shows exactly what it did; --dry-run only reports; --strict fails (exit 1) if anything
still names the template or a re-lock fails; --no-cargo skips the re-lock and rustfmt (no toolchain
or network: a rename check only). --license picks the project's license: `fsl` (FSL-1.1-ALv2, this repo's), `dual` (MIT OR
Apache-2.0, the template's), `mit` or `apache`; it sets every manifest's `license`, removes the
other license file and its links, and rewrites the README's License section and CONTRIBUTING's
line (omitted: left as it is). Running it again is a no-op. It writes .template.toml (the
template, the names, the tree it copied) for update.sh; --filter only renames stdin to stdout,
which is how update.sh --patch maps a template diff onto the project. Then follow docs/template.md.
"""
import argparse
import os
import re
import shutil
import subprocess
import sys

OLD_OWNER, OLD_REPO, OLD_PREFIX, OLD_BIN = "kaeawc", "rust-build", "rb", "rb"
# Lockfiles get the crate-prefix rule only: hashes in them can hold a bare "rb".
LOCKFILES = ("Cargo.lock", "bun.lock")
# The template machinery itself: it names the template on purpose and is never rewritten.
TEMPLATE_FILE = ".template.toml"
# strip.py and its tests are not among them: they name the tree's paths and get renamed with it.
OWN = (
    "scripts/template/init.py",
    "scripts/template/check.sh",
    "scripts/template/update.sh",
    "docs/template.md",
    ".github/workflows/template.yml",
    ".claude/skills/dogfood/",
    ".claude/skills/new-tool/",
    "scripts/template/new-tool-check.sh",
    TEMPLATE_FILE,
)
# Text that names the template's owner on purpose and stays: links to outside evidence, the
# repo-rules tool, the ci-setup action and the waaagh App broker action (docs/template.md says when to delete its workflow).
KEEP = re.compile(r"(?:kaeawc|tinkworks)/(golang-build|simee|auto-mobile|waaagh|lock-rules|release-plan|repo-rules|ci-setup)\b|~/kaeawc/")


# --license: the SPDX expression, the license files it keeps, and the README's License section.
CONTRIB = "Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you"
LICENSES = {
    "fsl": (
        "FSL-1.1-ALv2",
        ("LICENSE-FSL.md",),
        "Licensed under the [Functional Source License, Version 1.1, ALv2 Future License](LICENSE-FSL.md) "
        "(FSL-1.1-ALv2): the source is available, you may use it for anything except a competing service, and "
        f"each version becomes Apache-2.0 two years after its release. {CONTRIB} is licensed the same way.",
    ),
    "dual": (
        "MIT OR Apache-2.0",
        ("LICENSE-MIT", "LICENSE-APACHE"),
        "Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT) "
        f"at your option, the Rust ecosystem's usual dual license. {CONTRIB}, as defined in the Apache-2.0 "
        "license, shall be dual licensed as above, without any additional terms or conditions.",
    ),
    "mit": (
        "MIT",
        ("LICENSE-MIT",),
        f"Licensed under the [MIT license](LICENSE-MIT). {CONTRIB} shall be licensed as above, without any "
        "additional terms or conditions.",
    ),
    "apache": (
        "Apache-2.0",
        ("LICENSE-APACHE",),
        f"Licensed under the [Apache License, Version 2.0](LICENSE-APACHE). {CONTRIB}, as defined in the "
        "Apache-2.0 license, shall be licensed as above, without any additional terms or conditions.",
    ),
}
LICENSE_FILES = ("LICENSE-MIT", "LICENSE-APACHE", "LICENSE-FSL.md")
MANIFEST_LICENSE = re.compile(r'(?m)^license = "[^"]*"$')
README_LICENSE = re.compile(r"(?ms)^## License\n\n.*?(?=^## |\Z)")
CONTRIBUTING_LICENSE = re.compile(
    r"By contributing you agree that your contribution is (?:dual )?licensed under [^,]+,\s+as in\s+"
    r"the \[README\]\(README\.md#license\)\."
)


def git(*args, capture=True, stdin=None):
    return subprocess.run(["git", *args], check=True, text=True, capture_output=capture, input=stdin).stdout


def move(moves):
    """`git mv` for every {old: new}, with one git call for the index instead of one per file."""
    taken = [new for new in moves.values() if os.path.lexists(new)]
    if taken:
        sys.exit(f"init: can't move onto a path that exists: {', '.join(sorted(taken))}")
    index = []
    for entry in git("ls-files", "-sz").split("\0"):
        info, _, path = entry.partition("\t")
        if path in moves:
            none = "0" * len(info.split()[1])
            index += [f"0 {none}\t{path}", f"{info}\t{moves[path]}"]
    for old, new in moves.items():
        os.makedirs(os.path.dirname(new) or ".", exist_ok=True)
        os.rename(old, new)
    git("update-index", "-z", "--index-info", stdin="".join(f"{e}\0" for e in index))


def rules(name, bin_, owner, repo):
    upper = name.upper()
    # (pattern, replacement) in order; each pattern matches only the template's own names.
    return [
        (re.compile(rf"\b{OLD_OWNER}/{OLD_REPO}\b"), f"{owner}/{repo}"),
        # The template moved to tinkworks; links to its new home are renamed the same way.
        (re.compile(rf"\btinkworks/{OLD_REPO}\b"), f"{owner}/{repo}"),
        (re.compile(rf"\b{OLD_OWNER}/homebrew-tap\b"), f"{owner}/homebrew-tap"),
        (re.compile(rf"\b{OLD_OWNER}/tap/"), f"{owner}/tap/"),
        (re.compile(rf"@{OLD_OWNER}\b"), f"@{owner}"),
        (re.compile(rf"\bcom\.{OLD_OWNER}\."), f"com.{owner.lower()}."),
        # Other kaeawc/<repo> links point at outside evidence and stay.
        (re.compile(rf"(?<![\w-]){OLD_REPO}(?![\w])"), repo),
        # rb-core, rb_core, rb-test-, rb_job: the crate and identifier prefix. (Safe in lockfile
        # hashes too: base64 has no "-" or "_".)
        (re.compile(rf"(?<![\w.-]){OLD_PREFIX}([-_])(?=[\w\"'{{<$%*])"), rf"{name}\1"),
        (re.compile(rf"(?<![\w.]){OLD_PREFIX.upper()}_(?=[A-Z0-9])"), f"{upper}_"),
        (re.compile(rf"\bCARGO_BIN_EXE_{OLD_BIN}\b"), f"CARGO_BIN_EXE_{bin_}"),
        # The metrics prefix ("rb" -> rb_http_requests_total) follows the crate prefix, as the
        # metric names in tests and docs do.
        (re.compile(rf'(?<=Metrics::new\("){OLD_PREFIX}(?=")'), name),
        (re.compile(rf'(?<=with_prefix\("){OLD_PREFIX}(?=")'), name),
    ]


# The bare binary name: `rb serve`, apps/rb, name = "rb", rb::e2e. Not `.rb` (Ruby files) and not
# Python's open(path, "rb").
BARE = re.compile(rf"(?<![\w.$-])(?<!,\")(?<!, \")(?<!,')(?<!, '){OLD_BIN}(?![\w-])")


def rewrite(text, path, table, bin_):
    for pat, rep in table:
        text = pat.sub(rep, text)
    if not path.endswith(LOCKFILES):
        text = BARE.sub(bin_, text)
    return text


def filter_diff(text, table, bin_):
    """Rename a template diff for this project, file by file: a file of the template machinery
    (OWN) keeps the template's names, as init.py left it."""
    out, own = [], False
    for line in text.splitlines(keepends=True):
        m = re.match(r"diff --git a/(\S+) b/", line)
        if m:
            own = m.group(1).startswith(OWN)
        out.append(line if own else rewrite(line, "", table, bin_))
    return "".join(out)


def new_path(path, name, bin_, repo):
    parts = []
    for p in path.split("/"):
        if p == OLD_BIN:
            p = bin_
        elif re.match(rf"{OLD_PREFIX}[-_][a-z0-9]", p):
            p = name + p[len(OLD_PREFIX):]
        p = p.replace(OLD_REPO, repo)
        parts.append(p)
    return "/".join(parts)


def wrap(text, width=100):
    lines, line = [], ""
    for word in text.split():
        if line and len(line) + 1 + len(word) > width:
            lines.append(line)
            line = word
        else:
            line = f"{line} {word}" if line else word
    return "\n".join([*lines, line]) + "\n"


def check_license(choice):
    """Exits, before anything is written, if the files `choice` keeps aren't in the tree."""
    missing = [f for f in LICENSES[choice][1] if not os.path.isfile(f)]
    if missing:
        sys.exit(f"init: --license {choice} needs {', '.join(missing)}; take it from the template")


def apply_license(choice, dry_run):
    """Switch the project to one of LICENSES. Returns (files edited, paths removed, problems)."""
    spdx, keep, section = LICENSES[choice]
    word = "dual licensed" if " OR " in spdx else "licensed"
    edits = {}
    for f in git("ls-files", "-z").split("\0"):
        if f == "Cargo.toml" or f.endswith("/Cargo.toml"):
            with open(f, encoding="utf-8") as fh:
                text = fh.read()
            edits[f] = (text, MANIFEST_LICENSE.sub(f'license = "{spdx}"', text))
    problems = []
    for f, pat, new in (
        ("README.md", README_LICENSE, f"## License\n\n{wrap(section)}"),
        ("CONTRIBUTING.md", CONTRIBUTING_LICENSE,
         f"By contributing you agree that your contribution is {word} under {spdx}, as in\nthe [README](README.md#license)."),
    ):
        if not os.path.isfile(f):
            continue
        with open(f, encoding="utf-8") as fh:
            text = fh.read()
        if not pat.search(text):
            problems.append(f"{f}: no license text to rewrite; edit it by hand")
            continue
        edits[f] = (text, pat.sub(lambda _m, new=new: new, text, count=1))
    edited = 0
    for f, (old, new) in edits.items():
        if new != old:
            edited += 1
            if dry_run:
                print(f"edit {f} (license)")
            else:
                with open(f, "w", encoding="utf-8", newline="") as fh:
                    fh.write(new)
    # The other license file and every crate's link to it.
    drop = [
        f for f in git("ls-files", "-z").split("\0")
        if os.path.basename(f) in LICENSE_FILES and os.path.basename(f) not in keep
    ]
    for f in drop:
        if dry_run:
            print(f"remove {f}")
        else:
            # -f: a link the rename above just moved is staged, and plain `git rm` refuses it.
            git("rm", "-q", "-f", "--", f)
    return edited, len(drop), problems


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--name", required=True, help="crate prefix, e.g. acme")
    ap.add_argument("--bin", help="CLI binary (default: --name)")
    ap.add_argument("--repo", required=True, help="owner/name on GitHub")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--strict", action="store_true", help="exit 1 if anything still names the template")
    ap.add_argument("--no-cargo", action="store_true", help="skip the Cargo.lock re-lock and rustfmt")
    ap.add_argument("--license", choices=sorted(LICENSES), help="fsl, mit, apache or dual (MIT OR Apache-2.0); omitted: unchanged")
    ap.add_argument("--filter", action="store_true", help="rename stdin to stdout (update.sh --patch) and exit")
    a = ap.parse_args()
    bin_ = a.bin or a.name
    ident = re.compile(r"[a-z][a-z0-9]*")
    for flag, v in (("--name", a.name), ("--bin", bin_)):
        if not ident.fullmatch(v):
            sys.exit(f"init: {flag} {v!r}: lowercase letters and digits, starting with a letter")
    if not re.fullmatch(r"[A-Za-z0-9-]+/[A-Za-z0-9._-]+", a.repo):
        sys.exit(f"init: --repo {a.repo!r}: want owner/name")
    owner, repo = a.repo.split("/")
    table = rules(a.name, bin_, owner, repo)
    if a.filter:
        sys.stdout.write(filter_diff(sys.stdin.read(), table, bin_))
        return
    os.chdir(git("rev-parse", "--show-toplevel").strip())
    if not a.dry_run and git("status", "--porcelain").strip():
        sys.exit("init: the working tree has changes; commit or stash them first")
    if a.license:
        check_license(a.license)

    # The template's tree as it was copied: update.sh finds the template commit with this tree.
    tree = git("rev-parse", "HEAD^{tree}").strip()
    changed = 0
    files = [
        f
        for f in git("ls-files", "-z").split("\0")
        if f and os.path.isfile(f) and not os.path.islink(f) and not f.startswith(OWN)
    ]
    for f in files:
        with open(f, "rb") as fh:
            raw = fh.read()
        if b"\0" in raw[:8192]:
            continue
        try:
            text = raw.decode()
        except UnicodeDecodeError:
            continue
        out = rewrite(text, f, table, bin_)
        if out != text:
            changed += 1
            if a.dry_run:
                print(f"edit {f}")
            else:
                with open(f, "w", encoding="utf-8", newline="") as fh:
                    fh.write(out)

    moves = {}
    for f in git("ls-files", "-z").split("\0"):
        if f and new_path(f, a.name, bin_, repo) != f:
            moves[f] = new_path(f, a.name, bin_, repo)
    for old, new in sorted(moves.items()):
        if a.dry_run:
            print(f"move {old} -> {new}")
    if not a.dry_run:
        move(moves)
        # Directories the moves emptied (symlinked license files leave none behind).
        for old in moves:
            d = os.path.dirname(old)
            while d and os.path.isdir(d) and not os.listdir(d):
                os.rmdir(d)
                d = os.path.dirname(d)

    removed, problems = 0, []
    if a.license:
        edited, removed, problems = apply_license(a.license, a.dry_run)
        changed += edited

    if not a.dry_run and changed and not os.path.exists(TEMPLATE_FILE):
        with open(TEMPLATE_FILE, "w", encoding="utf-8") as fh:
            fh.write(
                "# Where this project came from, for scripts/template/update.sh (docs/template.md,\n"
                '# "Updating from the template"). update.sh turns `tree` into the template commit it\n'
                "# matches; `update.sh --mark` moves `commit` forward as you take the template's changes.\n"
                f'template = "{OLD_OWNER}/{OLD_REPO}"\n'
                f'name = "{a.name}"\n'
                f'bin = "{bin_}"\n'
                f'repo = "{owner}/{repo}"\n'
                f'tree = "{tree}"\n'
            )
    failed = bool(problems)
    for p in problems:
        print(f"init: license: {p}", file=sys.stderr)
    if not a.dry_run and changed and not a.no_cargo and shutil.which("cargo"):
        # Renamed packages move in Cargo.lock's order, and the binary's package keeps its old name
        # there (lockfiles get no bare-name rule): re-lock the workspace members, nothing else.
        # From the root, so fuzz/ doesn't switch to its nightly toolchain for this.
        for d in (".", "desktop", "fuzz"):
            manifest = os.path.join(d, "Cargo.toml")
            if os.path.isfile(os.path.join(d, "Cargo.lock")):
                cmd = ["cargo", "update", "--workspace", "--quiet", "--manifest-path", manifest]
                if subprocess.run(cmd, check=False).returncode:
                    print(f"init: re-lock failed: run `{' '.join(cmd)}`", file=sys.stderr)
                    failed = True
        # Renames change line lengths: restore rustfmt's layout. rustfmt directly for desktop/ and
        # fuzz/ (their own workspaces), as CI's static job does, so nothing is fetched.
        subprocess.run(["cargo", "fmt", "--all"], check=False)
        extra = [f for f in git("ls-files", "desktop/src", "fuzz/fuzz_targets").split() if f.endswith(".rs")]
        if extra:
            subprocess.run(["rustfmt", "--edition", "2024", *extra], check=False)
    print(
        f"init: {changed} files edited, {len(moves)} paths moved"
        + (f", {removed} license files removed" if removed else "")
        + (" (dry run)" if a.dry_run else "")
    )
    if a.dry_run:
        return
    left = leftovers()
    if left:
        print("Still naming the template (check each, then edit or keep):")
        print(left)
        failed = True
    if failed and a.strict:
        sys.exit(1)
    print("Next: docs/template.md (settings, secrets, what to strip).")


LEFT_PATTERN = rf"{OLD_REPO}|{OLD_OWNER}|\b{OLD_PREFIX}[-_][a-z]|\bRB_[A-Z]"
LEFT = re.compile(LEFT_PATTERN, re.IGNORECASE)


def leftovers():
    out = subprocess.run(
        ["git", "grep", "-nIi", "-E", LEFT_PATTERN, "--", ".", *(f":!{o}" for o in OWN)],
        text=True, capture_output=True, check=False,
    ).stdout
    # A line keeps its outside links, but anything else on it that names the template is reported.
    return "\n".join(l for l in out.splitlines() if LEFT.search(KEEP.sub("", l.split(":", 2)[-1])))


if __name__ == "__main__":
    main()
