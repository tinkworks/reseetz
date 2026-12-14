"""Replay test impact analysis over history. For each change (base..head), which workspace
crates a crate-graph classifier would rebuild and test, under three policies for files outside
any crate:

  naive   : a file outside every crate affects nothing (what a pure source-to-crate map does)
  conserv : changes.sh's not-Rust list affects nothing; any other file outside a crate = all
  runtime : like conserv, but a non-crate file read at run time by tests (strace map) selects
            only the test binaries that read it; workspace-wide config still = all

Usage: impact.py REPO OUT.json RUNTIME_MAP.json  base..head ...
"""
import json, os, subprocess, sys, tempfile, fnmatch
repo, out, rtmap_path = sys.argv[1:4]
changes = sys.argv[4:]
rtmap = json.load(open(rtmap_path)) if os.path.exists(rtmap_path) else {}
def git(*a, cwd=repo): return subprocess.run(["git",*a],cwd=cwd,capture_output=True,text=True,check=True).stdout
NOT_RUST_EXACT_RUST = {"docs/benchmarks.md","README.md","AGENTS.md"}
def not_rust(p):
    if p in NOT_RUST_EXACT_RUST: return False
    for pre in ("docs/","web/",".claude/",".github/ISSUE_TEMPLATE/","changelog.d/"):
        if p.startswith(pre): return True
    if p in (".github/workflows/web.yml",".github/workflows/desktop.yml",".github/workflows/miri.yml",
             ".github/workflows/ci-tick.yml",".github/workflows/app-broker.yml",".github/workflows/audit.yml",
             ".github/workflows/interaction-limits.yml",".github/dependabot.yml",".github/CODEOWNERS",
             "_typos.toml",".shellcheckrc",".editorconfig"): return True
    if p.endswith(".md") and ("/" not in p or p.startswith(".github/")): return True
    if p.startswith("LICENSE"): return True
    return False
GLOBAL = ("Cargo.toml","Cargo.lock","rust-toolchain.toml","clippy.toml","rustfmt.toml",".config/","build.rs",".cargo/")
def is_global(p): return p in GLOBAL or any(p.startswith(g) for g in GLOBAL if g.endswith("/"))
res=[]
for ch in changes:
    base, head = ch.split("..")
    files=[f for f in git("diff","--name-only",base,head).splitlines() if f]
    with tempfile.TemporaryDirectory() as d:
        wt=os.path.join(d,"wt")
        git("worktree","add","-q","--detach",wt,head)
        try:
            md=json.loads(subprocess.run(["cargo","metadata","--no-deps","--format-version","1","--offline"],cwd=wt,capture_output=True,text=True).stdout or "{}")
        finally:
            git("worktree","remove","--force",wt)
    pk={}
    for p in md.get("packages",[]):
        rel=os.path.relpath(os.path.dirname(p["manifest_path"]),wt)
        pk[p["name"]]=dict(dir=rel,deps=[x["name"] for x in p["dependencies"] if x.get("path")])
    names=set(pk)
    rdeps={n:set() for n in names}
    for n,v in pk.items():
        for d_ in v["deps"]:
            if d_ in rdeps: rdeps[d_].add(n)
    def closure(seed):
        s=set(seed); st=list(seed)
        while st:
            x=st.pop()
            for y in rdeps.get(x,()):
                if y not in s: s.add(y); st.append(y)
        return s
    def owner(f):
        best=None
        for n,v in pk.items():
            dd=v["dir"]
            if dd!="." and (f==dd or f.startswith(dd+"/")) and (best is None or len(dd)>len(pk[best]["dir"])): best=n
        return best
    direct=set(); outside=[]
    for f in files:
        o=owner(f)
        if o: direct.add(o)
        else: outside.append(f)
    naive=closure(direct)
    conserv=set(naive)
    allflag=False
    for f in outside:
        if not not_rust(f): allflag=True
    if allflag: conserv=set(names)
    rt=set(naive); rtall=False; rtbins=set()
    for f in outside:
        if not_rust(f) and f not in rtmap: continue
        if is_global(f) or f.startswith(".github/workflows/ci.yml") : rtall=True; continue
        if f in rtmap: rtbins.update(rtmap[f]); continue
        rtall=True  # outside any crate, not known to be unread: be conservative
    if rtall: rt=set(names)
    # strict: an outside file matters only if it is global build config, the job's own workflow,
    # or a file some test read at run time (then: the packages of the tests that read it)
    strict=set(naive); sall=False
    for f in outside:
        if is_global(f) or f==".github/workflows/ci.yml": sall=True
        elif f in rtmap:
            for t in rtmap[f]:
                strict.add("reseetz" if t.startswith(("e2e::","rb::")) else t.split("::")[0].replace("_","-"))
    if sall: strict=set(names)
    res.append(dict(change=ch,files=len(files),packages=len(names),direct=sorted(direct),outside=outside,
        naive=sorted(naive),conserv=sorted(conserv),runtime=sorted(rt),strict=sorted(strict),runtime_bins=sorted(rtbins)))
json.dump(res,open(out,"w"),indent=1)
