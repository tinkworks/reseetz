import json, sys, os, statistics as st
from datetime import datetime
D=sys.argv[1]
runs=json.load(open(f"{D}/runs.json"))
def t(s): return datetime.fromisoformat(s.replace("Z","+00:00"))
out={}
for r in runs:
    if r["name"] not in ("CI","Web","Miri") or r["conclusion"]!="success": continue
    jobs=json.load(open(f"{D}/jobs/{r['id']}.json"))["jobs"]
    done=[t(j["completed_at"]) for j in jobs if j.get("completed_at")]
    first=[t(j["started_at"]) for j in jobs if j.get("started_at") and j["conclusion"]!="skipped"]
    if not done or not first: continue
    wall=(max(done)-t(r["created_at"])).total_seconds()
    qs=(min(first)-t(r["created_at"])).total_seconds()
    crit=max(((t(j["completed_at"])-t(j["started_at"])).total_seconds(),j["name"]) for j in jobs if j.get("completed_at") and j["conclusion"]=="success" and j["name"]!="ci")
    out.setdefault((r["name"],r["event"]),[]).append((wall,qs,crit))
for k,v in sorted(out.items()):
    w=sorted(x[0] for x in v); q=[x[1] for x in v]
    from collections import Counter
    c=Counter(x[2][1] for x in v)
    print(k, "n=",len(v),"wall median",st.median(w),"p10",w[len(w)//10],"p90",w[(9*len(w))//10],"min",w[0],"max",w[-1],"| first job start median",st.median(q),"| longest job:",c.most_common(3))
