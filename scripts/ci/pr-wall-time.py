#!/usr/bin/env python3
"""Pull-request time to green: wall time to `ci`, the last job, and each job's queue and run time (#186).

    python3 -I scripts/ci/pr-wall-time.py [--repo OWNER/NAME] [--runs N | --since YYYY-MM-DD] [--json]
    python3 -I scripts/ci/pr-wall-time.py [--repo OWNER/NAME] PR [PR ...] [--json]
    python3 -I scripts/ci/pr-wall-time.py --from DIR [--json]

Live, it reads `gh api` for the last N successful pull-request runs of ci.yml (those created since
a date, or the successful runs of the named pull requests) and each run's `jobs?filter=latest`.
The repository is `--repo`, else the one `gh repo view` names. Offline (`--from DIR`) it reads
`runs.json` (the `workflow_runs` array, or the whole answer) and `jobs-<run id>.json` (the `jobs`
array, or the whole answer) saved from the same calls.

Wall time runs from the first job's `created_at` to `ci`'s `completed_at`. A run held behind a
canceled one (a concurrency group) was created earlier than its first job: `since run` counts from
the run's own `created_at` when `runs.json` has it. Queue wait is a job's `started_at` minus
`created_at`; run time is `completed_at` minus `started_at`. A skipped job (conclusion `skipped`,
or started == completed) is left out. The last job is the one that finished last before `ci`
(the job worth shortening); the longest is the one with the longest run time. They often differ.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import statistics
import subprocess
import sys
from datetime import datetime
from pathlib import Path

WORKFLOW = "ci.yml"
FINAL_JOB = "ci"


def ts(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()


def job_times(job):
    """(queue, run) seconds of a job that ran, else None (skipped, unfinished)."""
    if job.get("conclusion") == "skipped" or not job.get("started_at") or not job.get("completed_at"):
        return None
    created, started, done = ts(job["created_at"]), ts(job["started_at"]), ts(job["completed_at"])
    if started == done:
        return None
    return max(0.0, started - created), max(0.0, done - started)


def analyze(run, jobs):
    """One run's report, or None when it has no finished `ci`. `run` is {"id": ..., "created_at"?}."""
    final = next((j for j in jobs if j["name"] == FINAL_JOB and j.get("completed_at")), None)
    if final is None:
        return None
    first = min(ts(j["created_at"]) for j in jobs)
    rows = []
    for j in jobs:
        t = job_times(j)
        if t and j["name"] != FINAL_JOB:
            rows.append({"name": j["name"], "queue": t[0], "run": t[1], "end": ts(j["completed_at"])})
    last = max(rows, key=lambda r: r["end"], default=None)
    longest = max(rows, key=lambda r: r["run"], default=None)
    end = ts(final["completed_at"])
    held = None
    if run.get("created_at"):
        held = max(0.0, first - ts(run["created_at"]))
    return {
        "run": run["id"],
        "wall": end - first,
        "since_run": end - ts(run["created_at"]) if run.get("created_at") else None,
        "held": held,
        "jobs": [{k: r[k] for k in ("name", "queue", "run")} for r in rows],
        "last_job": last["name"] if last else None,
        "longest_job": longest["name"] if longest else None,
    }


def pct(values, q):
    """Nearest-rank percentile, so a published p90 is a value that was observed."""
    s = sorted(values)
    return s[max(0, -(-len(s) * q // 100) - 1)]


def stats(values):
    return {"median": statistics.median(values), "p90": pct(values, 90)} if values else None


def summarize(reports):
    per_job = {}
    last_count = {}
    longest_count = {}
    for r in reports:
        for j in r["jobs"]:
            per_job.setdefault(j["name"], []).append(j)
        if r["last_job"]:
            last_count[r["last_job"]] = last_count.get(r["last_job"], 0) + 1
        if r["longest_job"]:
            longest_count[r["longest_job"]] = longest_count.get(r["longest_job"], 0) + 1
    jobs = {
        name: {
            "runs": len(v),
            "queue": stats([j["queue"] for j in v]),
            "run": stats([j["run"] for j in v]),
            "last_in": last_count.get(name, 0),
            "longest_in": longest_count.get(name, 0),
        }
        for name, v in per_job.items()
    }
    return {
        "runs": len(reports),
        "wall": stats([r["wall"] for r in reports]),
        "since_run": stats([r["since_run"] for r in reports if r["since_run"] is not None]),
        "jobs": jobs,
    }


def fmt(seconds):
    s = int(round(seconds))
    return f"{s // 60}m{s % 60:02d}s"


def table(reports, summary):
    out = [f"{'run':<13}{'wall':>8}{'since run':>11}  {'last job':<20}longest job"]
    for r in reports:
        since = fmt(r["since_run"]) if r["since_run"] is not None else "-"
        out.append(f"{r['run']:<13}{fmt(r['wall']):>8}{since:>11}  {r['last_job'] or '-':<20}{r['longest_job'] or '-'}")
    w = summary["wall"]
    out.append(f"{'median':<13}{fmt(w['median']):>8}   p90 {fmt(w['p90'])}  over {summary['runs']} runs")
    out.append("")
    out.append(f"{'job':<24}{'runs':>5}{'queue med':>11}{'queue p90':>11}{'run med':>9}{'run p90':>9}{'last':>6}{'longest':>8}")
    for name, j in sorted(summary["jobs"].items(), key=lambda kv: -kv[1]["run"]["median"]):
        out.append(
            f"{name:<24}{j['runs']:>5}{fmt(j['queue']['median']):>11}{fmt(j['queue']['p90']):>11}"
            f"{fmt(j['run']['median']):>9}{fmt(j['run']['p90']):>9}{j['last_in']:>6}{j['longest_in']:>8}"
        )
    return "\n".join(out)


def gh(args, jq=None):
    cmd = ["gh", *args] + (["--jq", jq] if jq else [])
    p = subprocess.run(cmd, capture_output=True, text=True)
    if p.returncode != 0:
        sys.exit(f"pr-wall-time: {' '.join(cmd)} failed: {p.stderr.strip()}")
    return [json.loads(line) for line in p.stdout.splitlines() if line.strip()]


def api(path, jq, paginate=False):
    return gh(["api", *(["--paginate"] if paginate else []), path], jq)


def repo_name(arg):
    if arg:
        return arg
    out = subprocess.run(["gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner"], capture_output=True, text=True)
    if out.returncode != 0 or not out.stdout.strip():
        sys.exit(f"pr-wall-time: no --repo and `gh repo view` failed: {out.stderr.strip()}")
    return out.stdout.strip()


def live(args):
    repo = repo_name(args.repo)
    base = f"repos/{repo}/actions/workflows/{WORKFLOW}/runs?event=pull_request&status=success"
    if args.prs:
        runs = []
        for pr in args.prs:
            sha = api(f"repos/{repo}/pulls/{pr}", "{sha: .head.sha}")[0]["sha"]
            runs += api(f"{base}&head_sha={sha}&per_page=100", ".workflow_runs[]")
    else:
        query = f"{base}&per_page={min(args.runs, 100)}"
        if args.since:
            query += f"&created=%3E%3D{args.since}"
        runs = api(query, ".workflow_runs[]", args.since is not None or args.runs > 100)
        if not args.since:
            runs = runs[: args.runs]

    def jobs_of(run):
        return run, api(f"repos/{repo}/actions/runs/{run['id']}/jobs?filter=latest&per_page=100", ".jobs[]", True)

    with ThreadPoolExecutor(max_workers=8) as pool:  # one `gh` call per run
        return list(pool.map(jobs_of, runs))


def offline(directory):
    d = Path(directory)
    runs = json.loads((d / "runs.json").read_text())
    runs = runs["workflow_runs"] if isinstance(runs, dict) else runs
    pairs = []
    for r in runs:
        jobs = json.loads((d / f"jobs-{r['id']}.json").read_text())
        pairs.append((r, jobs["jobs"] if isinstance(jobs, dict) else jobs))
    return pairs


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("prs", nargs="*", type=int, metavar="PR", help="pull request numbers; replaces --runs")
    ap.add_argument("--repo", help="OWNER/NAME (default: the repository `gh repo view` names)")
    ap.add_argument("--runs", type=int, default=20, help="last N successful pull-request runs (default 20)")
    ap.add_argument("--since", help="runs created on or after this date (YYYY-MM-DD); replaces --runs")
    ap.add_argument("--from", dest="source", metavar="DIR", help="read runs.json and jobs-<id>.json from DIR, not gh")
    ap.add_argument("--json", action="store_true", help="print JSON, not a table")
    args = ap.parse_args(argv)
    if args.runs < 1:
        ap.error("--runs must be at least 1")
    pairs = offline(args.source) if args.source else live(args)
    reports = [r for r in (analyze(run, jobs) for run, jobs in pairs) if r]
    if not reports:
        sys.exit(f"pr-wall-time: no run with a finished {FINAL_JOB} job")
    summary = summarize(reports)
    if args.json:
        print(json.dumps({"summary": summary, "runs": reports}, indent=2))
    else:
        print(table(reports, summary))


if __name__ == "__main__":
    main(sys.argv[1:])
