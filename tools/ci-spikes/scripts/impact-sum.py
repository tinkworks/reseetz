import json, sys, statistics as st, collections
imp = json.load(open(sys.argv[1])); lst = json.load(open(sys.argv[2])); rt = json.load(open(sys.argv[3]))
tests = collections.Counter()
for k, v in lst["rust-suites"].items():
    tests[v["package-id"].split("#")[0].split("/")[-1]] += len(v["testcases"])
TOTAL = sum(tests.values())
def frac(pkgs): return sum(tests[p] for p in pkgs) / TOTAL
rows = []
for r in imp:
    files = r["files"]
    # tests that read a changed file at run time (from the strace map, current tree)
    import subprocess
    base, head = r["change"].split("..")
    changed = subprocess.run(["git", "-C", sys.argv[4], "diff", "--name-only", base, head], capture_output=True, text=True).stdout.split()
    readers = set()
    for f in changed:
        readers.update(rt.get(f, []))
    pkg_of = lambda t: "reseetz" if t.startswith(("e2e::", "rb::")) else t.split("::")[0].replace("_", "-")
    missed_naive = sorted(t for t in readers if pkg_of(t) not in r["naive"])
    rows.append((r["change"][:7] + ".." + r["change"].split("..")[1][:7], len(changed), frac(r["naive"]), frac(r["conserv"]), frac(r["runtime"]), len(missed_naive), frac(r["strict"]), r["outside"][:3]))
print(f"{'change':17} files  naive  conserv runtime  naive-misses  outside-crate files")
for c, n, a, b, d, m, z, o in rows:
    print(f"{c:17} {n:5}  {a:5.0%}  {b:6.0%}  {d:6.0%}  strict {z:5.0%} {m:5}         {o}")
for i, name in ((2, "naive"), (3, "conserv"), (4, "runtime"), (6, "strict")):
    xs = [r[i] for r in rows]
    print(f"{name:8} tests selected: median {st.median(xs):.0%}, mean {st.mean(xs):.0%}; changes selecting <50% of tests: {sum(x < .5 for x in xs)}/{len(xs)}; selecting none: {sum(x == 0 for x in xs)}")
print("changes where naive misses a runtime reader:", sum(r[5] > 0 for r in rows), "of", len(rows), "| total tests:", TOTAL)
