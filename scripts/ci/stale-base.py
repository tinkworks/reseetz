#!/usr/bin/env python3
"""Is a red pull request red because of main? (#148)

A pull request's CI run tests the PR merged with main as main was when the run started. If main
was red then, the PR goes red for a failure it didn't cause, and "Re-run failed jobs" tests the
same broken base again. This script says so, and refreshes the PRs a fix on main helps.

  stale-base.py explain        a PR run's `ci` job: record the base it tested (a `tested base`
                               notice) and, when jobs failed, say whether main was red at that
                               base or is red now, in the job summary
  stale-base.py refresh        a main run that went green after red: update the branch of each open
                               PR whose last run tested a base main was red at and failed the same
                               way; comment where the branch can't be updated (a conflict, a fork)
  stale-base.py failed-tests [junit.xml]
                               the `test` job: one `failed test` error annotation per failed test
                               (the first 10, GitHub's cap per step), so other runs can read them

The unit compared is a job; where both runs name failed tests (`failed test` annotations), the
failures must also share a test. Main's state at a commit is the verdict of main's first finished
run that included that commit (runs are coalesced, docs/ci.md).

Env: REPO, WORKFLOW (ci.yml), GH_TOKEN (reads); explain: SHA (the merge commit), BASE_SHA
(fallback), RUN_ID, GITHUB_STEP_SUMMARY; refresh: RUN_ID (the green main run; default the newest),
WRITE_TOKEN (writes; one that starts CI, an App token), DRY_RUN=1 or COMMENT_ONLY=1.
STALE_BASE_FIXTURES: a JSON file of saved API answers ({"<path>": answer}) to read instead of
GitHub; writes are then never sent. scripts/ci/stale-base.test.sh runs everything that way.
"""

import json
import os
import subprocess
import sys
import xml.etree.ElementTree as ET

ANNOTATION_CAP = 10
HISTORY = 100
VERDICTS = ("success", "failure")
FAILED = ("failure", "cancelled", "timed_out")
AGGREGATE = "ci"  # the job that reports the others; never compared


def log(line):
    print(line, file=sys.stderr)


class GitHub:
    def __init__(self, repo, fixtures=None):
        self.repo = repo
        self.saved = None
        if fixtures:
            with open(fixtures, encoding="utf-8") as f:
                self.saved = json.load(f)
        self.writes = []

    def get(self, path):
        path = path if path.startswith("repos/") else f"repos/{self.repo}/{path}"
        if self.saved is not None:
            if path not in self.saved:
                raise KeyError(f"no saved answer for GET {path}")
            return self.saved[path]
        done = subprocess.run(["gh", "api", path], capture_output=True, text=True, timeout=60)
        if done.returncode != 0:
            raise RuntimeError(f"GET {path}: {done.stderr.strip()}")
        return json.loads(done.stdout)

    def write(self, method, path, fields, token):
        """Returns True when GitHub took it. With saved answers, never sent. No token: GH_TOKEN's."""
        self.writes.append((method, path, fields))
        if self.saved is not None:
            # A saved answer may refuse a write: {"PUT repos/o/r/pulls/1/update-branch": false}.
            return self.saved.get(f"{method} repos/{self.repo}/{path}", True)
        command = ["gh", "api", "-X", method, f"repos/{self.repo}/{path}"]
        for key, value in fields.items():
            command += ["-f", f"{key}={value}"]
        env = dict(os.environ, GH_TOKEN=token) if token else None
        done = subprocess.run(command, capture_output=True, text=True, timeout=60, env=env)
        if done.returncode != 0:
            log(f"{method} {path}: {done.stderr.strip()}")
        return done.returncode == 0


class Main:
    """Main's recent history and the verdicts of its finished runs of one workflow."""

    def __init__(self, gh, workflow):
        self.gh = gh
        commits = gh.get(f"commits?sha=main&per_page={HISTORY}")
        self.index = {c["sha"]: i for i, c in enumerate(commits)}  # 0 is main's head
        runs = gh.get(f"actions/workflows/{workflow}/runs?branch=main&event=push&status=completed&per_page=100")
        # Newest first; only runs with a verdict (a cancelled one was superseded), on known commits.
        self.runs = [
            r for r in runs["workflow_runs"] if r["conclusion"] in VERDICTS and r["head_sha"] in self.index
        ]
        self.runs.sort(key=lambda r: self.index[r["head_sha"]])

    def at(self, sha):
        """Main's first finished run that included `sha`, or None."""
        i = self.index.get(sha)
        if i is None:
            return None
        covering = [r for r in self.runs if self.index[r["head_sha"]] <= i]
        return covering[-1] if covering else None

    def now(self):
        return self.runs[0] if self.runs else None


def base_name(job):
    """A matrix job's name without its matrix values: `integration (17)` is `integration`."""
    return job.split(" (", 1)[0]


def failures(gh, run_id):
    """{job: set of failed test names (empty when the job named none)} of a run's failed jobs."""
    jobs = gh.get(f"actions/runs/{run_id}/jobs?per_page=100")["jobs"]
    out = {}
    for job in jobs:
        name = base_name(job["name"])
        if name == AGGREGATE or job.get("conclusion") not in FAILED:
            continue
        tests = out.setdefault(name, set())
        for note in gh.get(f"check-runs/{job['id']}/annotations?per_page=100"):
            if note.get("title") == "failed test":
                tests.add(note["message"].strip())
    return out


def shared(mine, theirs):
    """The failures of `mine` that `theirs` has too: {job: tests in both}. A job matches when
    either side named no tests; otherwise only through a test both name."""
    out = {}
    for job, tests in mine.items():
        if job not in theirs:
            continue
        other = theirs[job]
        if tests and other:
            both = tests & other
            if both:
                out[job] = both
        else:
            out[job] = set()
    return out


def describe(job, tests):
    named = ", ".join(f"`{t}`" for t in sorted(tests))
    return f"`{job}`" + (f" ({named})" if named else "")


def tested_base(gh, sha, fallback):
    try:
        parents = gh.get(f"commits/{sha}")["parents"]
    except (KeyError, RuntimeError) as e:
        log(f"base of {sha}: {e}")
        parents = []
    # A pull request run's commit merges the PR head (second parent) into main (first).
    return parents[0]["sha"] if len(parents) == 2 else fallback


def explain(gh, env, out):
    base = tested_base(gh, env["SHA"], env.get("BASE_SHA", ""))
    if not base:
        log("no base to report")
        return
    print(f"::notice title=tested base::{base}")
    mine = failures(gh, env["RUN_ID"])
    if not mine:
        return
    main = Main(gh, env["WORKFLOW"])
    i = main.index.get(base)
    lines = []
    if i is None:
        lines.append(f"This run tested main at `{base[:9]}`, more than {HISTORY} commits behind main now.")
    else:
        lines.append(f"This run tested main at `{base[:9]}`; main has {i} commit(s) since.")
    then, now = main.at(base), main.now()
    red_then = shared(mine, failures(gh, then["id"])) if then and then["conclusion"] == "failure" else {}
    red_now = shared(mine, failures(gh, now["id"])) if now and now["conclusion"] == "failure" else {}
    for job in sorted(mine):
        what = describe(job, red_then.get(job) or red_now.get(job) or set())
        if job in red_now:
            lines.append(f"- {what}: red on main now too. Not this PR's failure: wait for main's fix.")
        elif job in red_then:
            fixed = f" since `{now['head_sha'][:9]}`" if now and now["conclusion"] == "success" else ""
            lines.append(
                f"- {what}: main was red the same way at the base this run tested, and is green{fixed}."
                " Update the branch (merge main) to test the fixed base: a re-run tests the old one again."
            )
        else:
            lines.append(f"- {describe(job, mine[job])}: not red on main at that base, nor now. Likely this PR's.")
    print("\n" + "\n".join(lines), file=out)


def refresh(gh, env):
    """Returns the decisions, one line each: `update #N`, `comment #N`, `comment failed #N`, or `skip #N: <why>`."""
    main = Main(gh, env["WORKFLOW"])
    run_id = env.get("RUN_ID")
    if run_id:
        this = next((r for r in main.runs if str(r["id"]) == str(run_id)), None)
    else:
        this = main.now()
    if not this or this["conclusion"] != "success":
        return ["main is not green at that run: nothing to refresh"]
    older = [r for r in main.runs if main.index[r["head_sha"]] > main.index[this["head_sha"]]]
    red = []
    for r in older:
        if r["conclusion"] == "success":
            break
        red.append(r)
    if not red:
        return ["main was not red before this run: nothing to refresh"]
    # Bases main's red runs covered: from the newest red run's head back to the last green run.
    lo = main.index[red[0]["head_sha"]]
    hi = main.index[older[len(red)]["head_sha"]] if len(older) > len(red) else len(main.index)
    broken = {}
    for r in red:
        for job, tests in failures(gh, r["id"]).items():
            broken.setdefault(job, set()).update(tests)
    fixed_at = this["head_sha"]
    decisions = []
    for pr in gh.get("pulls?state=open&base=main&per_page=100"):
        n, head = pr["number"], pr["head"]["sha"]
        runs = gh.get(f"actions/workflows/{env['WORKFLOW']}/runs?event=pull_request&head_sha={head}&per_page=20")
        done = [r for r in runs["workflow_runs"] if r["status"] == "completed"]
        if not done:
            decisions.append(f"skip #{n}: no finished run")
            continue
        last = done[0]
        if last["conclusion"] != "failure":
            decisions.append(f"skip #{n}: last run {last['conclusion']}")
            continue
        base = pr_run_base(gh, last, n)
        i = main.index.get(base)
        if i is None or not lo <= i < hi:
            decisions.append(f"skip #{n}: tested {base[:9] or 'an unknown base'}, not one main was red at")
            continue
        same = shared(failures(gh, last["id"]), broken)
        if not same:
            decisions.append(f"skip #{n}: failed for another reason")
            continue
        why = ", ".join(describe(job, tests) for job, tests in sorted(same.items()))
        decisions.append(act(gh, env, pr, base, fixed_at, why))
    return decisions


def pr_run_base(gh, run, number):
    """The base a PR run tested: its `ci` job's `tested base` notice, else what the run says."""
    for job in gh.get(f"actions/runs/{run['id']}/jobs?per_page=100")["jobs"]:
        if job["name"] != AGGREGATE:
            continue
        for note in gh.get(f"check-runs/{job['id']}/annotations?per_page=100"):
            if note.get("title") == "tested base":
                return note["message"].strip()
    for pr in run.get("pull_requests") or []:
        if pr["number"] == number:
            return pr["base"]["sha"]
    return ""


def act(gh, env, pr, base, fixed_at, why):
    n, head = pr["number"], pr["head"]["sha"]
    repo = (pr["head"].get("repo") or {}).get("full_name")
    token = env.get("WRITE_TOKEN", "")
    dry = env.get("DRY_RUN") == "1"
    if repo == gh.repo and env.get("COMMENT_ONLY") != "1":
        if dry or gh.write("PUT", f"pulls/{n}/update-branch", {"expected_head_sha": head}, token):
            return f"update #{n}: {why}"
    marker = f"<!-- stale-base:{fixed_at} -->"
    if not dry and gh.saved is None:
        comments = gh.get(f"issues/{n}/comments?per_page=100")
        if any(marker in c.get("body", "") for c in comments):
            return f"skip #{n}: already told about {fixed_at[:9]}"
    body = (
        f"{marker}\nThis PR's last CI run tested main at `{base[:9]}`, where main was red: {why}. "
        f"Main is green again since `{fixed_at[:9]}`. Merge main into this branch to run CI on the fixed "
        "base; a re-run tests the old base again (docs/ci.md, \"My PR is red: is it me?\")."
    )
    if not dry and not gh.write("POST", f"issues/{n}/comments", {"body": body}, token):
        return f"comment failed #{n}: {why}"
    return f"comment #{n}: {why}"


def failed_tests(path):
    if not os.path.exists(path):
        return []
    names = []
    for case in ET.parse(path).getroot().iter("testcase"):
        if case.find("failure") is not None or case.find("error") is not None:
            names.append(f"{case.get('classname', '')} {case.get('name', '')}".strip())
    return names


def escape(text):
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def main(argv):
    if not argv or argv[0] not in ("explain", "refresh", "failed-tests"):
        print(__doc__, file=sys.stderr)
        return 2
    if argv[0] == "failed-tests":
        names = failed_tests(argv[1] if len(argv) > 1 else "target/nextest/ci/junit.xml")
        for name in names[:ANNOTATION_CAP]:
            print(f"::error title=failed test::{escape(name)}")
        return 0
    env = dict(os.environ)
    gh = GitHub(env["REPO"], env.get("STALE_BASE_FIXTURES"))
    if argv[0] == "explain":
        summary = env.get("GITHUB_STEP_SUMMARY")
        if summary:
            with open(summary, "a", encoding="utf-8") as out:
                explain(gh, env, out)
        else:
            explain(gh, env, sys.stdout)
        return 0
    for line in refresh(gh, env):
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
