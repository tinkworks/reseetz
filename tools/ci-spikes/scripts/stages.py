import json, sys, os, statistics as st
from datetime import datetime
D = sys.argv[1]  # the dir fetch-ci.sh wrote
runs = json.load(open(f"{D}/runs.json"))
def t(s): return datetime.fromisoformat(s.replace("Z","+00:00")) if s else None
def dt(a,b):
    a,b=t(a),t(b)
    return (b-a).total_seconds() if a and b else None
def cat(name):
    n=name.lower()
    if n=="set up job": return "runner_setup"
    if "actions/checkout" in n and not n.startswith("post"): return "checkout"
    if n.startswith("post run actions/checkout"): return "teardown"
    if n=="complete job": return "teardown"
    if "rustup" in n or "toolchain" in n: return "toolchain"
    if "install-action" in n or "pip install" in n or "setup-bun" in n or "binstall" in n or "actionlint" in n or n.startswith("run echo \"list=") or "tools.sh" in n: return "tools"
    if n.startswith("post run swatinem") or (n.startswith("post") and "cache" in n): return "cache_save"
    if "swatinem/rust-cache" in n or "actions/cache" in n: return "cache_restore"
    if "changes.sh" in n: return "classify"
    if "upload-artifact" in n: return "upload"
    if "bun install" in n: return "deps_install"
    if "cargo" in n or "make " in n or "bun " in n or "bunx" in n or "playwright" in n or "lint.sh" in n or "check-unsafe" in n or "rustfmt" in n: return "work"
    return "other"
rows=[]
for r in runs:
    if r["name"] not in ("CI","Web","Miri","Release"): continue
    p=f"{D}/jobs/{r['id']}.json"
    if not os.path.exists(p): continue
    jobs=json.load(open(p))["jobs"]
    for j in jobs:
        if not j.get("started_at") or j["conclusion"] in (None,"skipped","cancelled"): continue
        c={}
        for s in j.get("steps",[]):
            if s["conclusion"] in ("skipped",None): continue
            d=dt(s["started_at"],s["completed_at"]) or 0
            k=cat(s["name"]); c[k]=c.get(k,0)+d
        rows.append(dict(run=r["id"],wf=r["name"],event=r["event"],concl=r["conclusion"],job=j["name"],jobid=j["id"],
            queue=dt(j["created_at"],j["started_at"]),dur=dt(j["started_at"],j["completed_at"]),
            sha=r["head_sha"], **c))
json.dump(rows,open(f"{D}/rows.json","w"))
cats=["queue","runner_setup","checkout","classify","toolchain","tools","cache_restore","deps_install","work","upload","cache_save","teardown","other","dur"]
def med(xs): xs=[x for x in xs if x is not None]; return st.median(xs) if xs else 0
def show(filt,title):
    sel=[x for x in rows if filt(x)]
    print(f"\n## {title}  (n jobs={len(sel)})")
    print("job".ljust(12)+"n".rjust(4)+"".join(c[:8].rjust(9) for c in cats))
    for job in sorted(set(x["job"] for x in sel)):
        js=[x for x in sel if x["job"]==job]
        print(job[:12].ljust(12)+str(len(js)).rjust(4)+"".join(f"{med([x.get(c,0) if c not in ('queue','dur') else x[c] for x in js]):9.0f}" for c in cats))
show(lambda x:x["wf"]=="CI" and x["event"]=="pull_request" and x["concl"]=="success","CI pull_request (green runs), median seconds per job")
show(lambda x:x["wf"]=="CI" and x["event"]=="push","CI push to main, median seconds")
show(lambda x:x["wf"]=="Web" and x["event"]=="pull_request","Web pull_request")
show(lambda x:x["wf"]=="Miri" ,"Miri")
