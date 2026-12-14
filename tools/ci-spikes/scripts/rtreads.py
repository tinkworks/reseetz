"""From an `strace -f -y` log of a nextest run, the repository files each test reads at run time
(opened, stat'ed, read as a directory or exec'd), attributed to the test process that is the
nearest ancestor. Writes {path: [binary::test, ...]} for repo paths and a per-test summary."""
import re, sys, json, os, collections
log, root, out = sys.argv[1:4]
root = os.path.realpath(root) + "/"
parent = {}; test_of = {}
clone = re.compile(r'^(\d+) (?:<\.\.\. )?(?:clone3?|vfork|fork)\b.*= (\d+)\s*$')
execv = re.compile(r'^(\d+) execve\("([^"]+)", \[(.*?)\]')
path_ret = re.compile(r'= \d+<([^>]+)>\s*$')
quoted = re.compile(r'^(\d+) (?:<\.\.\. )?(openat|stat|statx|newfstatat|readlink|access|execve)\b[^"]*"([^"]+)"')
reads = collections.defaultdict(set)
lines = open(log, errors="replace").read().splitlines()
# pass 1: ancestry and test roots
for l in lines:
    m = clone.match(l)
    if m: parent[m.group(2)] = m.group(1); continue
    m = execv.match(l)
    if m and "/target/ci/deps/" in m.group(2) and '"--exact"' in m.group(3):
        args = re.findall(r'"([^"]*)"', m.group(3))
        name = args[args.index("--exact") + 1]
        test_of[m.group(1)] = os.path.basename(m.group(2)).rsplit("-", 1)[0] + "::" + name
def owner(pid):
    seen = 0
    while pid and seen < 64:
        if pid in test_of: return test_of[pid]
        pid = parent.get(pid); seen += 1
    return None
for l in lines:
    pid = l.split(" ", 1)[0]
    t = owner(pid)
    if not t: continue
    cands = []
    m = path_ret.search(l)
    if m: cands.append(m.group(1))
    m = quoted.match(l)
    if m and m.group(3).startswith("/"): cands.append(m.group(3))
    for p in cands:
        p = os.path.normpath(p)
        if p.startswith(root) and "/target/" not in p and "/.git/" not in p and not p.endswith("/.git"):
            rel = p[len(root):]
            reads[rel].add(t)
tests = sorted(set(test_of.values()))
per_test = collections.Counter()
for p, ts in reads.items():
    for t in ts: per_test[t] += 1
json.dump({p: sorted(ts) for p, ts in sorted(reads.items())}, open(out, "w"), indent=1)
print("tests traced", len(tests), "| tests reading repo files at run time", len(per_test), "| distinct repo paths", len(reads))
for t, n in per_test.most_common(12): print(f"  {n:4} {t}")
top = collections.Counter()
for p in reads:
    top[p.split("/")[0]] += 1
print("paths by top dir:", dict(top))
