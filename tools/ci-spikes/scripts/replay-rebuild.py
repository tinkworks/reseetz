"""How much of the workspace a PR rebuilds with scripts/ci/workspace-cache.sh, replayed on main.

    replay-rebuild.py [N]      main's last N first-parent commits (default 150), from a full clone

Each commit that touches a workspace crate or a manifest stands for a PR. Its entry was saved at
the commit before it, or `lag` merges earlier (main's coalesced runs). The PR rebuilds the crates
with a file changed since the entry, and every crate that depends on them, weighted by the `.rs`
bytes of today's checkout; a manifest, the lockfile, `.cargo/` or the toolchain changed since the
entry means a full build. Crate layout is today's (`cargo metadata`), an approximation for old
commits. Prints, per lag: median share rebuilt, how many PRs rebuild half or less, full builds.
"""
import json, os, subprocess, re, statistics, sys
def g(*a): return subprocess.check_output(['git',*a],text=True)
md=json.loads(subprocess.check_output(['cargo','metadata','--format-version','1'],text=True))
ws=set(md['workspace_members'])
pk={p['id']:p for p in md['packages'] if p['id'] in ws}
root=md['workspace_root']+'/'
dirs={p['name']:p['manifest_path'][len(root):].rsplit('/',1)[0] for p in pk.values()}
deps={pk[n['id']]['name']:{pk[d['pkg']]['name'] for d in n['deps'] if d['pkg'] in pk} for n in md['resolve']['nodes'] if n['id'] in pk}
rdeps={n:set() for n in deps}
for n,ds in deps.items():
    for d in ds: rdeps[d].add(n)
size={}
for n,d in dirs.items():
    out=g('ls-files','-z','--',d).split('\0')
    size[n]=sum(os.path.getsize(f) for f in out if f.endswith('.rs') and os.path.exists(f))
tot=sum(size.values())
commits=g('rev-list','--first-parent','-n',sys.argv[1] if len(sys.argv) > 1 else '150','origin/main').split()[::-1]
FULL=re.compile(r'(^|/)Cargo\.(toml|lock)$|^\.cargo/|^rust-toolchain\.toml$')
def owner(f):
    best=None
    for n,d in dirs.items():
        if f.startswith(d+'/') and (best is None or len(d)>len(dirs[best])): best=n
    return best
for lag in [0,1,3,5]:
    fr=[];full=0;cnt=0
    for i in range(6,len(commits)):
        base=commits[i-1-lag]; c=commits[i]
        files=g('diff','--name-only',base,c).split()
        own=g('diff','--name-only',commits[i-1],c).split()
        if not any(owner(f) or FULL.search(f) for f in own): continue   # PR touching no Rust: doesn't count
        cnt+=1
        if any(FULL.search(f) for f in files): full+=1; fr.append(1.0); continue
        hit={owner(f) for f in files}-{None}
        todo=list(hit)
        while todo:
            x=todo.pop()
            for r in rdeps[x]:
                if r not in hit: hit.add(r); todo.append(r)
        fr.append(sum(size[n] for n in hit)/tot)
    print(f"lag {lag}: n={cnt} median rebuilt {statistics.median(fr)*100:.0f}%; half or less: {sum(f<=0.5 for f in fr)*100/cnt:.0f}%; full builds {full}")
print("share of .rs bytes:", {n: f"{size[n]*100/tot:.0f}%" for n in sorted(size, key=size.get, reverse=True)})
