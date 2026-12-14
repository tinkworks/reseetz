import re, sys, os, json, statistics as st
from datetime import datetime
D=sys.argv[1]
TS=re.compile(r'^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+)Z (.*)$')
ANSI=re.compile(r'\x1b\[[0-9;]*m')
def ts(s): return datetime.fromisoformat(s[:26])
res=[]
for line in open(f"{D}/joblist.txt"):
    jid,job,ev=line.split()
    p=f"{D}/logs/{jid}.txt"
    if not os.path.exists(p): continue
    L=[]
    for l in open(p,errors="replace"):
        m=TS.match(l.rstrip("\n"))
        if m: L.append((ts(m.group(1)),ANSI.sub("",m.group(2))))
    groups=[(i,t,s[len("##[group]Run "):]) for i,(t,s) in enumerate(L) if s.startswith("##[group]Run ")]
    post=[t for t,s in L if s.startswith("Post job cleanup")]
    def span(pred):
        for k,(i,t,s) in enumerate(groups):
            if pred(s):
                end = groups[k+1][1] if k+1<len(groups) else (post[0] if post else L[-1][0])
                return t,end
        return None
    r=dict(jid=jid,job=job,event=ev)
    sp=span(lambda s:s.startswith("rustup")); r["toolchain"]=(sp[1]-sp[0]).total_seconds() if sp else None
    sp=span(lambda s:s.startswith("Swatinem")); r["cache_restore"]=(sp[1]-sp[0]).total_seconds() if sp else None
    r["cache_hit"]=any("full match: true" in s for _,s in L)
    r["cache_miss"]=any("No cache found" in s for _,s in L)
    sz=[s for _,s in L if s.startswith("Cache Size:")]; r["cache_mb"]=int(re.search(r'\((\d+) B\)',sz[0]).group(1))/1e6 if sz else None
    comp=[(t,s) for t,s in L if s.strip().startswith("Compiling ") or s.strip().startswith("Checking ") or s.strip().startswith("Documenting ")]
    fin=[(t,s) for t,s in L if s.strip().startswith("Finished ") and "profile" in s]
    r["units"]=len(comp); r["ws_units"]=sum("/home/runner/work" in s for _,s in comp)
    r["dep_units"]=r["units"]-r["ws_units"]
    # cargo compile wall: sum of each Finished's reported seconds
    r["compile"]=sum(float(re.search(r'in ([\d.]+)(m?s)',s).group(1))*(60 if re.search(r'in [\d.]+m ',s) else 1) for _,s in fin if re.search(r'in ([\d.]+)s',s))
    summ=[s for _,s in L if s.strip().startswith("Summary [")]
    r["test_exec"]=float(re.search(r'\[\s*([\d.]+)s\]',summ[0]).group(1)) if summ else None
    r["tests"]=int(re.search(r'\] (\d+) tests? run',summ[0]).group(1)) if summ else None
    res.append(r)
json.dump(res,open(f"{D}/logsplit.json","w"),default=str)
def med(xs):
    xs=[x for x in xs if x is not None]; return (st.median(xs),min(xs),max(xs),len(xs)) if xs else None
for job in ("test","build","lint","coverage"):
    for hit in (True,False):
        js=[r for r in res if r["job"]==job and r["cache_hit"]==hit]
        if not js: continue
        print(f"{job:9} cache_full_hit={hit!s:5} n={len(js):3}", {k:(tuple(round(v,1) for v in med([r[k] for r in js])) if med([r[k] for r in js]) else None) for k in ("toolchain","cache_restore","cache_mb","compile","test_exec","units","ws_units","dep_units")})
