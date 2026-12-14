#!/usr/bin/env python3
"""Splits `perf script` samples into categories: categorize.py CATEGORIES.tsv [TOP] < perf-script.txt

Each sample is a stack, leaf first. It counts towards the category of the first frame, from the
leaf up, whose symbol matches a pattern in CATEGORIES.tsv; a sample that matches nothing is
`other`. perf samples on-CPU time only, so idle threads and threads blocked on another thread
aren't counted, and time waiting on a subprocess or a sleep doesn't show (docs/development.md,
"Where an operation's time goes"). Prints a Markdown table, largest share first; with TOP, also
the TOP frames that decided each category, to check the map.
"""

import re
import sys

ESCAPES = {"$LT$": "<", "$GT$": ">", "$RF$": "&", "$BP$": "*", "$C$": ",", "$SP$": "@", "$u20$": " ",
           "$u27$": "'", "$u5b$": "[", "$u5d$": "]", "$u7b$": "{", "$u7d$": "}", "$u7e$": "~", "$u3b$": ";"}


def demangle_v0(sym):
    """Rust v0 mangling (`_RNvMNtCs…_3mio4pollNtB2_4Poll4poll`) to its identifiers in order
    (`mio::poll::Poll::poll`). Not a full demangler: generic arguments and closures come out as
    more identifiers, which is enough to name the crate a frame runs in (the first one)."""
    s, i, idents = sym.split(".")[0], 2, []
    while i < len(s):
        c = s[i]
        if c.isdigit():
            j = i
            while j < len(s) and s[j].isdigit():
                j += 1
            n = int(s[i:j])
            if j < len(s) and s[j] == "_":
                j += 1
            if s[j:j + n]:
                idents.append(s[j:j + n])
            i = j + n
        elif c in "sB":  # a disambiguator `s<base62>_` or a back-reference `B<base62>_`
            k = s.find("_", i)
            i = len(s) if k < 0 else k + 1
        else:
            i += 1
    return "::".join(idents)


def demangle(sym):
    """A frame's name with its crate first: Rust v0 or legacy mangling, or as given."""
    if sym.startswith("_R"):
        return demangle_v0(sym)
    m = re.match(r"_?_ZN(.*)E", sym)
    if not m:
        return sym
    rest, parts = m.group(1), []
    while rest and rest[0].isdigit():
        n = re.match(r"\d+", rest).group(0)
        rest = rest[len(n):]
        parts.append(rest[: int(n)])
        rest = rest[int(n):]
    if parts and re.fullmatch(r"h[0-9a-f]{16}", parts[-1]):
        parts.pop()
    out = "::".join(parts)
    for k, v in ESCAPES.items():
        out = out.replace(k, v)
    return out.replace("..", "::").lstrip("_<&*( ")


def rules(path):
    out = []
    for line in open(path):
        if line.strip() and not line.startswith("#"):
            pattern, category = line.rstrip("\n").split("\t")
            out.append((re.compile(pattern), category))
    return out


def frames(lines):
    """Yields each sample's frames (leaf first) as demangled names, kernel frames as `[kernel]`."""
    stack = []
    for line in lines:
        if not line.strip():
            if stack:
                yield stack
            stack = []
        elif line[0] in " \t":
            m = re.match(r"\s*[0-9a-f]+\s+(.*?)\s+\((.*)\)\s*$", line)
            if m:
                sym, dso = m.groups()
                sym = re.sub(r"\+0x[0-9a-f]+$", "", sym)
                stack.append("[kernel]" if "kernel" in dso else demangle(sym))
    if stack:
        yield stack


def main():
    rs = rules(sys.argv[1])
    top = int(sys.argv[2]) if len(sys.argv) > 2 else 0
    counts, deciders, total = {}, {}, 0
    for stack in frames(sys.stdin):
        cat, frame = next(((c, f) for f in stack for (p, c) in rs if p.search(f)), ("other", stack[0]))
        counts[cat] = counts.get(cat, 0) + 1
        key = (cat, frame[:120])
        deciders[key] = deciders.get(key, 0) + 1
        total += 1
    if not total:
        sys.exit("no samples")
    print("| Category | Share | Samples |\n| --- | --- | --- |")
    for cat, n in sorted(counts.items(), key=lambda kv: -kv[1]):
        print(f"| {cat} | {100 * n / total:.0f}% | {n} |")
    print(f"| total | 100% | {total} |")
    for cat in sorted(counts, key=lambda c: -counts[c]) if top else []:
        print(f"\n{cat}:")
        for (c, f), n in sorted(((k, v) for k, v in deciders.items() if k[0] == cat), key=lambda kv: -kv[1])[:top]:
            print(f"  {n:6d}  {f}")


if __name__ == "__main__":
    main()
