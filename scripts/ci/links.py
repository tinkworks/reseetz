#!/usr/bin/env python3
"""Relative links in the tracked Markdown files resolve: the file or directory exists and, for a
Markdown target, the #anchor is one of its headings (GitHub's slugs) or an explicit id. Links to
other sites aren't fetched: CI stays offline and a flaky site can't fail a PR.

    scripts/ci/links.py [file.md ...]     default: every tracked *.md

A changelog fragment (changelog.d/*.md but its README) is read from the repository root, where
release folds it into CHANGELOG.md.

Prints one `path:line: link: reason` per broken link and exits 1 if there are any.
"""
import os
import re
import subprocess
import sys
import urllib.parse

INLINE = re.compile(r"!?\[(?:[^\[\]]|\[[^\]]*\])*\]\(\s*<?([^)\s>]+)>?(?:\s+[\"'(][^)]*)?\)")
REFDEF = re.compile(r"^\s{0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s+.*)?$")
# ATX: a closing run of # goes only when a space precedes it (`# C#` keeps its #).
HEADING = re.compile(r"^\s{0,3}(#{1,6})\s+(.*?)(?:\s+#+)?\s*$")
# Setext: a paragraph line underlined with === (h1) or --- (h2).
SETEXT = re.compile(r"^\s{0,3}(=+|-+)\s*$")
PARAGRAPH = re.compile(r"^\s{0,3}[^\s#>|<*+\-=`~]")
EXPLICIT = re.compile(r"""<a\s+[^>]*(?:id|name)\s*=\s*["']([^"']+)["']""", re.IGNORECASE)
FENCE = re.compile(r"^\s{0,3}(`{3,}|~{3,})")
FRAGMENT = re.compile(r"^changelog\.d/(?!README\.md$)[^/]+\.md$")
CODE = re.compile(r"(`+)(?:(?!\1).)+?\1")


def lines_outside_code(text, blank_code=True):
    """(line number, line) for lines outside fenced blocks, with inline code spans blanked unless
    blank_code is false (headings keep their code text: GitHub's slug does)."""
    fence = None
    for n, line in enumerate(text.splitlines(), 1):
        m = FENCE.match(line)
        if fence:
            if m and m.group(1)[0] == fence[0] and len(m.group(1)) >= len(fence):
                fence = None
            continue
        if m:
            fence = m.group(1)
            continue
        yield n, CODE.sub(lambda c: " " * len(c.group(0)), line) if blank_code else line


def slug(heading):
    """GitHub's heading anchor: lowercase, markup and punctuation dropped, spaces to hyphens."""
    h = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", heading)  # links keep their text
    h = re.sub(r"<[^>]+>", "", h).replace("`", "").lower()
    h = re.sub(r"[^\w\- ]", "", h)
    return h.replace(" ", "-")


_anchors = {}


def anchors(path):
    if path not in _anchors:
        found, seen = set(), {}
        with open(path, encoding="utf-8") as f:
            text = f.read()
        prev = ""
        for _, line in lines_outside_code(text, blank_code=False):
            m = HEADING.match(line)
            title = m.group(2) if m else None
            if title is None and SETEXT.match(line) and PARAGRAPH.match(prev):
                title = prev.strip()
            prev = line
            if title is not None:
                s = slug(title)
                k = seen.get(s, 0)
                seen[s] = k + 1
                found.add(s if k == 0 else f"{s}-{k}")
            found.update(a.lower() for a in EXPLICIT.findall(line))
        _anchors[path] = found
    return _anchors[path]


def check(md, root):
    bad = []
    with open(md, encoding="utf-8") as f:
        text = f.read()
    for n, line in lines_outside_code(text):
        targets = INLINE.findall(line)
        m = REFDEF.match(line)
        if m:
            targets.append(m.group(1))
        for link in targets:
            if re.match(r"^[a-z][a-z0-9+.-]*:", link, re.IGNORECASE) or link.startswith("//"):
                continue  # http:, https:, mailto:, ...: not checked offline
            target, _, anchor = link.partition("#")
            target = urllib.parse.unquote(target)
            if target.startswith("/"):
                path = os.path.join(root, target.lstrip("/"))
            elif target:
                base = "" if FRAGMENT.match(md) else os.path.dirname(md)
                path = os.path.normpath(os.path.join(base, target))
            else:
                path = md
            if not os.path.exists(path):
                bad.append(f"{md}:{n}: {link}: no such file")
            elif anchor and path.endswith(".md") and os.path.isfile(path):
                if urllib.parse.unquote(anchor).lower() not in anchors(path):
                    bad.append(f"{md}:{n}: {link}: no heading #{anchor} in {os.path.relpath(path)}")
    return bad


def main():
    root = subprocess.run(["git", "rev-parse", "--show-toplevel"], check=True, text=True, capture_output=True).stdout.strip()
    os.chdir(root)
    files = sys.argv[1:] or subprocess.run(["git", "ls-files", "*.md"], check=True, text=True, capture_output=True).stdout.split()
    bad = [b for f in files if os.path.isfile(f) for b in check(f, root)]
    print("\n".join(bad)) if bad else None
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
