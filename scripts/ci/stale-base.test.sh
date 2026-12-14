#!/usr/bin/env bash
# Tests for stale-base.py on saved API answers, no network: which job failures a PR run shares with
# main at the base it tested and with main now, and which open PRs a green main after a red one
# refreshes (updates, comments on, or leaves alone).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

python3 -I - "$here/stale-base.py" <<'E'
import importlib.util
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest

path = sys.argv.pop(1)
spec = importlib.util.spec_from_file_location("stale_base", path)
sb = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sb)
sb.log = lambda line: None

R = "o/r"
P = f"repos/{R}"
# Main, newest first: m0 is the head.
MAIN = [f"m{i}" + "0" * 38 for i in range(10)]
EXPORT = "reseetz::e2e export_works"
CLOCK = "reseetz-core clock::bound"


def m(i):
    return MAIN[i]


class Saved:
    """Saved API answers, built up per test."""

    def __init__(self):
        self.a = {f"{P}/commits?sha=main&per_page=100": [{"sha": s} for s in MAIN]}
        self.main_runs = []
        self.prs = []
        self.next_job = 1000

    def main_run(self, run_id, at, conclusion, failed=()):
        self.main_runs.append({"id": run_id, "head_sha": m(at), "conclusion": conclusion})
        self.jobs(run_id, failed)

    def jobs(self, run_id, failed=(), notes=()):
        """failed: (job name, [tests]) pairs; every other job passes. notes: the `ci` job's."""
        jobs = [{"id": self.job(["tested base"], notes), "name": "ci", "conclusion": "failure" if failed else "success"}]
        for name, tests in failed:
            jobs.append({"id": self.job(["failed test"], tests), "name": name, "conclusion": "failure"})
        jobs.append({"id": self.job([], []), "name": "static", "conclusion": "success"})
        self.a[f"{P}/actions/runs/{run_id}/jobs?per_page=100"] = {"jobs": jobs}

    def job(self, titles, messages):
        self.next_job += 1
        self.a[f"{P}/check-runs/{self.next_job}/annotations?per_page=100"] = [
            {"title": titles[0], "message": text} for text in messages
        ]
        return self.next_job

    def pr(self, n, base, conclusion="failure", failed=(), fork=False, notice=True, refuse=False):
        head = f"h{n:02}".ljust(40, "0")
        repo = {"full_name": "someone/r" if fork else R}
        self.prs.append({"number": n, "head": {"sha": head, "repo": repo}})
        run_id = 5000 + n
        run = {"id": run_id, "status": "completed", "conclusion": conclusion,
               "pull_requests": [{"number": n, "base": {"sha": m(base)}}]}
        self.a[f"{P}/actions/workflows/ci.yml/runs?event=pull_request&head_sha={head}&per_page=20"] = {
            "workflow_runs": [run]
        }
        self.jobs(run_id, failed, [m(base)] if notice else [])
        if refuse:
            self.a[f"PUT {P}/pulls/{n}/update-branch"] = False

    def github(self):
        self.a[f"{P}/actions/workflows/ci.yml/runs?branch=main&event=push&status=completed&per_page=100"] = {
            "workflow_runs": self.main_runs
        }
        self.a[f"{P}/pulls?state=open&base=main&per_page=100"] = self.prs
        gh = sb.GitHub(R)
        gh.saved = self.a
        return gh


def red_episode():
    """Main green at m6, red at m4 and m2 (the export test), green again at m0."""
    s = Saved()
    s.main_run(100, 0, "success")
    s.main_run(101, 2, "failure", [("test", [EXPORT])])
    s.main_run(102, 4, "failure", [("test", [EXPORT])])
    s.main_run(103, 6, "success")
    s.main_run(104, 8, "success")
    return s


class Refresh(unittest.TestCase):
    def run_refresh(self, s, **env):
        gh = s.github()
        env = {"WORKFLOW": "ci.yml", "RUN_ID": "100"} | env
        return sb.refresh(gh, env), gh.writes

    def test_updates_only_the_prs_the_fix_helps(self):
        s = red_episode()
        s.pr(1, 3, failed=[("test", [EXPORT])])  # tested a red base, failed the same test
        s.pr(2, 3, failed=[("test", [CLOCK])])  # red base, but its own test
        s.pr(3, 7, failed=[("test", [EXPORT])])  # tested a green base
        s.pr(4, 3, failed=[("test", [EXPORT])], fork=True)  # can't update a fork's branch
        s.pr(5, 4, failed=[("lint", [])])  # a job main never failed
        s.pr(6, 3, conclusion="success")
        s.pr(7, 5, failed=[("test", [EXPORT, CLOCK])], refuse=True)  # a conflict: comment instead
        s.pr(8, 2, failed=[("test", [EXPORT])], notice=False)  # no notice: the run's own base
        s.pr(9, 6, failed=[("test", [EXPORT])])  # the last green run's head: green
        s.pr(10, 1, failed=[("test", [EXPORT])])  # first covered by the green run
        decisions, writes = self.run_refresh(s)
        got = [d.split(":")[0] for d in decisions]
        self.assertEqual(got, [
            "update #1", "skip #2", "skip #3", "comment #4", "skip #5", "skip #6", "comment #7",
            "update #8", "skip #9", "skip #10",
        ])
        self.assertIn(f"`test` (`{EXPORT}`)", decisions[0])
        self.assertEqual(writes[0], ("PUT", "pulls/1/update-branch", {"expected_head_sha": "h01".ljust(40, "0")}))
        comments = [w for w in writes if w[0] == "POST"]
        self.assertEqual([w[1] for w in comments], ["issues/4/comments", "issues/7/comments"])
        self.assertIn(f"<!-- stale-base:{m(0)} -->", comments[0][2]["body"])
        self.assertIn("`m30000000`", comments[0][2]["body"])

    def test_a_job_naming_no_tests_matches_by_job(self):
        s = Saved()
        s.main_run(100, 0, "success")
        s.main_run(101, 2, "failure", [("integration (17)", [])])
        s.main_run(102, 4, "success")
        s.pr(1, 3, failed=[("integration (16)", [])])
        s.pr(2, 3, failed=[("integration (17)", [EXPORT])])  # main named no test: job match
        self.assertEqual([d.split(":")[0] for d in self.run_refresh(s)[0]], ["update #1", "update #2"])

    def test_nothing_when_main_was_not_red(self):
        s = Saved()
        s.main_run(100, 0, "success")
        s.main_run(101, 3, "success")
        s.pr(1, 3, failed=[("test", [EXPORT])])
        decisions, writes = self.run_refresh(s)
        self.assertEqual(decisions, ["main was not red before this run: nothing to refresh"])
        self.assertEqual(writes, [])

    def test_nothing_when_this_run_is_red(self):
        s = red_episode()
        decisions, _ = self.run_refresh(s, RUN_ID="101")
        self.assertEqual(decisions, ["main is not green at that run: nothing to refresh"])

    def test_red_since_the_oldest_run_known(self):
        s = Saved()
        s.main_run(100, 0, "success")
        s.main_run(101, 5, "failure", [("test", [EXPORT])])
        s.pr(1, 9, failed=[("test", [EXPORT])])
        self.assertEqual([d.split(":")[0] for d in self.run_refresh(s)[0]], ["update #1"])

    def test_default_run_is_mains_newest(self):
        s = red_episode()
        s.pr(1, 3, failed=[("test", [EXPORT])])
        self.assertEqual([d.split(":")[0] for d in self.run_refresh(s, RUN_ID="")[0]], ["update #1"])

    def test_dry_run_and_comment_only(self):
        s = red_episode()
        s.pr(1, 3, failed=[("test", [EXPORT])])
        decisions, writes = self.run_refresh(s, DRY_RUN="1")
        self.assertEqual((decisions[0].split(":")[0], writes), ("update #1", []))
        decisions, writes = self.run_refresh(red_episode_with_pr(), COMMENT_ONLY="1")
        self.assertEqual(decisions[0].split(":")[0], "comment #1")
        self.assertEqual([w[0] for w in writes], ["POST"])

    def test_refused_comment_is_reported(self):
        s = red_episode_with_pr()
        s.a[f"POST {P}/issues/1/comments"] = False
        decisions, _ = self.run_refresh(s, COMMENT_ONLY="1")
        self.assertEqual(decisions[0].split(":")[0], "comment failed #1")


def red_episode_with_pr():
    s = red_episode()
    s.pr(1, 3, failed=[("test", [EXPORT])])
    return s


class Explain(unittest.TestCase):
    def explain(self, s, base, failed):
        s.a[f"{P}/commits/merge"] = {"parents": [{"sha": m(base)}, {"sha": "head"}]}
        s.jobs(7, failed)
        out, notes = io.StringIO(), io.StringIO()
        real = sys.stdout
        sys.stdout = notes
        try:
            sb.explain(s.github(), {"SHA": "merge", "BASE_SHA": "x", "RUN_ID": "7", "WORKFLOW": "ci.yml"}, out)
        finally:
            sys.stdout = real
        return notes.getvalue(), out.getvalue()

    def test_red_at_the_base_and_fixed_since(self):
        notes, text = self.explain(red_episode(), 3, [("test", [EXPORT])])
        self.assertEqual(notes, f"::notice title=tested base::{m(3)}\n")
        self.assertIn("tested main at `m30000000`; main has 3 commit(s) since.", text)
        self.assertIn(f"- `test` (`{EXPORT}`): main was red the same way at the base this run tested, and is green since `m00000000`.", text)

    def test_its_own_failure(self):
        _, text = self.explain(red_episode(), 3, [("test", [CLOCK])])
        self.assertIn(f"- `test` (`{CLOCK}`): not red on main at that base, nor now. Likely this PR's.", text)
        _, text = self.explain(red_episode(), 7, [("test", [EXPORT])])
        self.assertIn("Likely this PR's.", text)

    def test_red_on_main_now(self):
        s = Saved()
        s.main_run(100, 0, "failure", [("lint", [])])
        s.main_run(101, 2, "success")
        _, text = self.explain(s, 2, [("lint", []), ("test", [EXPORT])])
        self.assertIn("- `lint`: red on main now too. Not this PR's failure: wait for main's fix.", text)
        self.assertIn("Likely this PR's.", text)

    def test_green_says_nothing_but_the_base(self):
        notes, text = self.explain(red_episode(), 3, [])
        self.assertEqual((notes, text), (f"::notice title=tested base::{m(3)}\n", ""))

    def test_base_from_the_event_when_not_a_merge(self):
        s = red_episode()
        s.a[f"{P}/commits/merge"] = {"parents": [{"sha": m(1)}]}
        self.assertEqual(sb.tested_base(s.github(), "merge", m(4)), m(4))

    def test_far_behind(self):
        s = red_episode()
        s.a[f"{P}/commits/merge"] = {"parents": [{"sha": "old"}, {"sha": "head"}]}
        s.jobs(7, [("test", [EXPORT])])
        out = io.StringIO()
        real, sys.stdout = sys.stdout, io.StringIO()
        try:
            sb.explain(s.github(), {"SHA": "merge", "RUN_ID": "7", "WORKFLOW": "ci.yml"}, out)
        finally:
            sys.stdout = real
        self.assertIn("more than 100 commits behind", out.getvalue())


class FailedTests(unittest.TestCase):
    def test_annotations_from_junit(self):
        xml = """<?xml version="1.0"?><testsuites><testsuite name="reseetz">
<testcase name="ok" classname="reseetz::e2e"/>
<testcase name="export_works" classname="reseetz::e2e"><failure message="x">boom</failure></testcase>
<testcase name="clock::bound" classname="reseetz-core"><error/></testcase>
</testsuite></testsuites>"""
        with tempfile.TemporaryDirectory(prefix="reseetz-test-") as d:
            junit = os.path.join(d, "junit.xml")
            with open(junit, "w") as f:
                f.write(xml)
            self.assertEqual(sb.failed_tests(junit), [EXPORT, CLOCK])
            run = subprocess.run([sys.executable, "-I", path, "failed-tests", junit], capture_output=True, text=True)
            self.assertEqual(run.stdout, f"::error title=failed test::{EXPORT}\n::error title=failed test::{CLOCK}\n")
            self.assertEqual(sb.failed_tests(os.path.join(d, "none.xml")), [])
        self.assertEqual(sb.escape("a%b\nc"), "a%25b%0Ac")


class Cli(unittest.TestCase):
    def test_refresh_from_a_file_of_saved_answers(self):
        s = red_episode_with_pr()
        s.github()
        with tempfile.TemporaryDirectory(prefix="reseetz-test-") as d:
            saved = os.path.join(d, "saved.json")
            with open(saved, "w") as f:
                json.dump(s.a, f)
            env = {"PATH": os.environ["PATH"], "REPO": R, "WORKFLOW": "ci.yml", "RUN_ID": "100",
                   "STALE_BASE_FIXTURES": saved}
            run = subprocess.run([sys.executable, "-I", path, "refresh"], capture_output=True, text=True, env=env)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertTrue(run.stdout.startswith("update #1: `test`"), run.stdout)

    def test_usage(self):
        run = subprocess.run([sys.executable, "-I", path], capture_output=True, text=True)
        self.assertEqual(run.returncode, 2)


result = unittest.main(argv=["stale-base"], exit=False, verbosity=0).result
sys.exit(0 if result.wasSuccessful() else 1)
E
echo "stale-base.py: ok"
