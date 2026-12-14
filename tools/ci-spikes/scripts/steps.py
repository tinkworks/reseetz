"""Seconds a job step takes across workflow runs, from the GitHub API (needs `gh`).

    steps.py <job> <step> --workflow ci.yml --sha <head-sha>...   that workflow's runs of these commits
    steps.py <job> <step> --workflow ci.yml [--branch main] [--event push] [--last 15]

<job> is a job's name or a matrix job's base name ("integration" matches "integration (postgres
15)"; "test" doesn't match the Hosts workflow's "test (macos)" unless that workflow is asked for).
<step> matches step names by substring, case ignored, as the job page shows them ("toolchain",
"rustup", "Playwright"); several, comma-separated, are summed per job, so a stage split into steps
counts once; "" matches every step (the job's time). Green steps only. Prints one line per job,
then n, median and range. Pin a published sample with --sha: --last moves as runs land.
"""
import argparse, json, statistics, subprocess
from datetime import datetime

REPO = "tinkworks/rust-build"


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", path]))


def t(s):
    return datetime.fromisoformat(s.replace("Z", "+00:00"))


def main():
    p = argparse.ArgumentParser(usage=__doc__)
    p.add_argument("job")
    p.add_argument("steps")
    p.add_argument("--workflow", required=True, help="workflow file, e.g. ci.yml")
    p.add_argument("--sha", nargs="+", help="head commits whose runs to read")
    p.add_argument("--branch")
    p.add_argument("--event")
    p.add_argument("--last", default="15")
    a = p.parse_args()
    steps = a.steps.split(",")
    if a.sha:
        # The runs API matches full SHAs only; a short one is expanded through the commits API.
        shas = [x if len(x) == 40 else api(f"repos/{REPO}/commits/{x}")["sha"] for x in a.sha]
        runs = [r for sha in shas for r in api(f"repos/{REPO}/actions/runs?head_sha={sha}&per_page=50")["workflow_runs"]]
        runs = [r for r in runs if r["path"] == f".github/workflows/{a.workflow}" and r["status"] == "completed"]
    else:
        q = f"repos/{REPO}/actions/workflows/{a.workflow}/runs?status=completed&per_page={a.last}"
        if a.branch:
            q += f"&branch={a.branch}"
        if a.event:
            q += f"&event={a.event}"
        runs = api(q)["workflow_runs"]
    vals = []
    for r in runs:
        for j in api(f"repos/{REPO}/actions/runs/{r['id']}/jobs?per_page=100")["jobs"]:
            if j["name"] != a.job and not j["name"].startswith(a.job + " ("):
                continue
            got = [
                (t(s["completed_at"]) - t(s["started_at"])).total_seconds()
                for s in j.get("steps") or []
                if s.get("conclusion") == "success" and s.get("completed_at")
                and any(x.lower() in s["name"].lower() for x in steps)
            ]
            if got:
                vals.append(sum(got))
                print(f"{r['head_sha'][:7]} {r['event']:12} {j['name']:28} {sum(got):4.0f} s")
    if vals:
        print(f"n={len(vals)} median={statistics.median(vals):.1f} s range={min(vals):.0f}-{max(vals):.0f} s")


if __name__ == "__main__":
    main()
