#!/usr/bin/env bash
# Tests for the VM pool without a VM or GitHub: whose runs vm.py trusts, what `serve` does step by
# step, that ci.yml asks for the labels vm.py registers, and the check inside the VM.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/vm-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

python3 -I - "$here/vm.py" <<'E'
import copy
import http.client
import importlib.util
import io
import os
import re
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

path = Path(sys.argv.pop(1))
spec = importlib.util.spec_from_file_location("vm", path)
vm = importlib.util.module_from_spec(spec)
spec.loader.exec_module(vm)
real_log, vm.log = vm.log, lambda message: None
REPO, ME = "home/repo", "me"


def a_run(number=1, **changes):
    run = {
        "id": number, "run_attempt": 1, "status": "queued", "conclusion": None, "head_branch": "topic",
        "event": "pull_request", "path": vm.WORKFLOW,
        "repository": {"full_name": REPO}, "head_repository": {"full_name": REPO},
        "actor": {"login": ME}, "triggering_actor": {"login": ME},
        "head_sha": "c" * 40, "run_started_at": f"2026-12-13T00:{number:02}:00Z",
    }
    return run | changes


class FakeGitHub:
    """Lists and cancels runs the way GitHub does, as far as vm.py depends on it."""

    repo = REPO
    page = 50

    def __init__(self):
        self.all, self.hosted, self.made, self.forgotten, self.main_at = [], set(), [], [], "a" * 40
        self.broken, self.waits = False, ["static", "lint", "test"]
        self.running = []  # Jobs that a runner of ours has started.
        self.heads, self.cancels, self.reruns = {"topic": "c" * 40}, [], []
        self.variable, self.switches = None, []
        self.sticky = False  # Does a run that runs again ask for the pool again?
        self.pending = set()  # Runs without jobs yet: an older run of their branch hasn't ended.
        self.lost = []  # For each coming write of the variable: does it work, though its answer is lost?

    def runs(self):
        newest_first = sorted(self.all, key=lambda run: run["id"], reverse=True)
        return copy.deepcopy(newest_first[:self.page])

    def run(self, run_id):
        return copy.deepcopy(self.find(run_id))

    def find(self, run_id):
        return next(run for run in self.all if run["id"] == run_id)

    def jobs(self, run):
        return [] if run["id"] in self.pending else [
            {"status": status, "labels": ["ubuntu-latest"] if run["id"] in self.hosted else [vm.label(run, job)]}
            for status, jobs in (("queued", self.waits), ("in_progress", self.running)) for job in jobs
        ]

    def cancel(self, run_id, force):
        self.cancels.append((run_id, force))
        if force:  # Without it `ci`, which has `if: always()`, still waits for its runner.
            self.end(run_id, "cancelled")

    def end(self, run_id, conclusion):
        self.find(run_id).update(status="completed", conclusion=conclusion)

    def rerun(self, run_id):
        run = self.find(run_id)
        if run["status"] != "completed":
            raise RuntimeError("This workflow is already running")
        self.reruns.append((run_id, self.variable))
        run.update(status="queued", conclusion=None, run_attempt=run["run_attempt"] + 1)
        if self.variable != ME and not self.sticky:
            self.hosted.add(run_id)

    def head(self, branch):
        return self.heads.get(branch)

    def switch(self, value):
        works = self.lost.pop(0) if self.lost else None
        if works is not False:
            self.variable = value
            self.switches.append(value)
        if works is not None:
            raise RuntimeError("no answer")

    def switched(self):
        return self.variable

    def runner(self, run, job):
        if self.broken and job == "test":
            raise RuntimeError("no")
        self.made.append(vm.label(run, job))
        return f"config-{job}"

    def forget(self, run_id=None, jobs=vm.JOBS):
        self.forgotten.append(run_id if jobs == vm.JOBS else (run_id, jobs))

    def main(self):
        return self.main_at


class FakeLima:
    def __init__(self):
        self.booted, self.alive, self.started, self.at = 0, set(), {}, "a" * 12
        self.reason = None

    def base(self):
        return "base"

    def unsafe(self):
        return self.reason

    def clear(self):
        self.alive.clear()

    def commit(self):
        return self.at

    def build(self, commit, fresh):
        self.at = commit[:12]

    def boot(self):
        self.booted += 1
        self.alive.add(f"vm{self.booted}")
        return f"vm{self.booted}"

    def start_jobs(self, name, configs):
        self.started[name] = self.started.get(name, {}) | configs

    def delete(self, name):
        self.alive.remove(name)


# What GitHub.run answers for a run that was deleted.
DELETED = {"id": 1, "run_attempt": None, "status": "completed", "conclusion": "deleted"}


class Trusted(unittest.TestCase):
    def test_only_my_pull_request_from_my_branch(self):
        self.assertTrue(vm.trusted(a_run(), REPO, ME))
        self.assertTrue(vm.trusted(a_run(path=vm.WORKFLOW + "@refs/pull/1/merge"), REPO, ME))
        for changes in (
            {"event": "push"},
            {"event": "pull_request_target"},
            {"path": ".github/workflows/other.yml"},
            {"repository": {"full_name": "someone/repo"}},
            {"head_repository": {"full_name": "someone/repo"}},
            {"head_repository": None},  # The fork was deleted.
            {"actor": {"login": "someone"}},
            {"triggering_actor": {"login": "someone"}},
        ):
            self.assertFalse(vm.trusted(a_run(**changes), REPO, ME), changes)


class Serve(unittest.TestCase):
    def setUp(self):
        self.github, self.lima = FakeGitHub(), FakeLima()
        self.pool = vm.Pool(self.github, self.lima, ME, lambda work: work())
        self.pool.open()
        self.pool.step()

    def steps(self, start, seconds):
        for now in range(start, start + seconds + 1, vm.POLL_SECONDS):
            self.pool.step(now)

    def test_a_run_gets_its_own_vm_and_the_vm_goes_with_it(self):
        self.github.all = [a_run()]
        self.pool.step()
        self.assertEqual(list(self.lima.started), ["vm1"])
        self.assertEqual(list(self.lima.started["vm1"]), ["static", "lint", "test"])
        self.assertEqual(self.lima.alive, {"vm1", "vm2"})
        self.pool.step()
        self.assertEqual(len(self.github.made), 3)
        # `ci` waits for the others, so its runner comes when it does, in the same VM.
        self.github.waits = ["ci"]
        self.pool.step()
        self.assertEqual(self.github.made[3:], ["vm-1-1-ci"])
        self.assertIn("ci", self.lima.started["vm1"])
        self.github.all[0] |= {"status": "completed", "conclusion": "success"}
        self.pool.step()
        self.assertEqual(self.lima.alive, {"vm2"})
        self.assertEqual(self.github.forgotten, [1])

    def test_no_runner_for_a_run_that_is_not_trusted(self):
        self.github.all = [a_run(head_repository={"full_name": "someone/repo"})]
        self.pool.step()
        self.assertEqual((self.github.made, self.lima.started), ([], {}))

    def test_no_runner_for_a_run_on_githubs_machines(self):
        self.github.all, self.github.hosted = [a_run()], {1}
        self.pool.step()
        self.assertEqual(self.github.made, [])

    def test_a_run_with_a_job_the_pool_does_not_know_is_moved(self):
        # A run from before ci.yml's jobs changed. `lint` is known, `fmt` is not.
        self.github.all, self.github.waits = [a_run(1), a_run(2)], ["fmt", "lint"]
        self.assertEqual(vm.waiting(a_run(1), self.github.jobs(a_run(1))), ["lint", "fmt"])
        self.steps(0, 10)
        self.assertEqual((self.github.made, self.lima.started), ([], {}))
        self.assertEqual(self.github.reruns, [(1, vm.PAUSED), (2, vm.PAUSED)])

    def test_an_unknown_job_that_comes_later_moves_the_run(self):
        self.github.all = [a_run()]
        self.pool.step(0)
        self.github.waits, self.github.running = ["fmt"], ["lint"]
        self.steps(2, 10)
        self.assertEqual((self.pool.busy, self.github.reruns), ({}, [(1, vm.PAUSED)]))
        self.assertNotIn("vm1", self.lima.alive)
        self.assertNotIn("vm-1-1-fmt", self.github.made)

    def test_another_attempts_label_is_not_ours(self):
        jobs = [{"status": "queued", "labels": ["vm-1-2-lint", "vm-11-1-lint", "ubuntu-latest"]}]
        self.assertEqual(vm.waiting(a_run(1), jobs), [])

    def test_a_run_started_again_gets_a_new_vm(self):
        self.github.all = [a_run()]
        self.pool.step()
        self.github.all[0]["run_attempt"] = 2
        self.pool.step()
        self.assertEqual(list(self.lima.started), ["vm1", "vm2"])
        self.assertIn("vm-1-2-test", self.github.made)
        self.assertNotIn("vm1", self.lima.alive)

    def test_at_most_max_runs_at_once(self):
        self.github.all = [a_run(number) for number in range(1, 5)]
        for _ in range(4):
            self.pool.step()
        self.assertEqual(len(self.pool.busy), vm.MAX_RUNS)
        self.assertEqual(len(self.lima.alive), vm.MAX_RUNS + 1)

    def test_a_failure_to_register_leaves_no_vm_behind(self):
        self.github.all, self.github.broken = [a_run()], True
        self.pool.step()
        self.assertEqual(self.pool.busy, {})
        self.assertEqual(self.lima.alive, {"vm2"})
        self.assertEqual(self.github.forgotten, [1])
        self.github.broken = False
        self.pool.step()
        self.assertEqual(list(self.lima.started), ["vm2"])

    def test_a_failure_spares_the_jobs_that_already_run(self):
        self.github.all, self.github.waits = [a_run()], ["lint"]
        self.pool.step()
        self.github.waits, self.github.broken = ["test"], True
        self.pool.step()
        self.assertIn("vm1", self.lima.alive)
        self.assertEqual(self.github.forgotten, [(1, ["test"])])
        self.github.broken = False
        self.pool.step()
        self.assertEqual(list(self.lima.started["vm1"]), ["lint", "test"])

    def test_many_failures_spare_the_jobs_that_still_run(self):
        self.github.all, self.github.waits = [a_run()], ["lint"]
        self.pool.step()
        self.github.waits, self.github.running, self.github.broken = ["test"], ["lint"], True
        for _ in range(vm.TRIES + 2):
            self.pool.step()
        self.assertIn("vm1", self.lima.alive)
        self.assertEqual(self.github.forgotten, [(1, ["test"])] * vm.TRIES)
        # `lint` has ended: now `test` gets another VM.
        self.github.running, self.github.broken = [], False
        self.pool.step()
        self.assertNotIn("vm1", self.lima.alive)
        self.assertEqual(list(self.lima.started["vm2"]), ["test"])

    def test_the_run_that_waited_longest_goes_first(self):
        self.github.all = [a_run(number) for number in (1, 2, 3)]
        self.assertEqual([run["id"] for run in self.github.runs()], [3, 2, 1])
        self.pool.step()
        self.pool.step()
        self.assertEqual((vm.MAX_RUNS, list(self.pool.busy)), (2, [1, 2]))
        self.github.end(1, "success")
        self.pool.step()
        self.assertEqual(list(self.pool.busy), [2, 3])

    def test_a_run_started_again_waits_from_then(self):
        self.github.all = [a_run(1, run_attempt=2, run_started_at="2026-12-13T01:00:00Z"), a_run(2)]
        self.pool.step()
        self.assertEqual(list(self.pool.busy), [2])

    def test_a_waiting_run_that_github_no_longer_lists_is_served(self):
        self.github.page = 3
        self.github.all = [a_run(number) for number in (1, 2, 3)]
        self.pool.step()
        self.pool.step()
        self.github.all += [a_run(number) for number in (4, 5, 6)]
        self.github.hosted = {4, 5, 6}
        self.github.end(1, "success")
        self.pool.step()
        self.assertEqual(list(self.pool.busy), [2, 3])

    def test_a_run_that_never_works_is_given_up(self):
        self.github.all, self.github.broken = [a_run()], True
        for _ in range(vm.TRIES + 2):
            self.pool.step()
        self.assertEqual(self.lima.booted, vm.TRIES + 1)
        self.github.all.append(a_run(2))
        self.github.broken = False
        self.pool.step()
        self.assertEqual(list(self.pool.busy), [2])

    def test_a_run_without_an_end_gives_its_vm_back(self):
        self.github.all = [a_run()]
        self.pool.step(now=0)
        self.pool.step(now=vm.RUN_SECONDS + 1)
        self.pool.step(now=vm.RUN_SECONDS + 2)
        self.assertEqual((self.pool.busy, self.lima.alive), ({}, {"vm2"}))

    def test_the_base_follows_main_and_the_spare_follows_the_base(self):
        self.github.main_at = "b" * 40
        self.pool.step(now=vm.REFRESH_SECONDS - 1)
        self.assertEqual(self.lima.at, "a" * 12)
        self.pool.step(now=vm.REFRESH_SECONDS)
        self.assertEqual(self.lima.at, "b" * 12)
        self.pool.step(now=vm.REFRESH_SECONDS + 1)
        self.assertEqual(self.lima.alive, {"vm2"})


    def test_a_short_queue_keeps_the_pool_on(self):
        self.github.all = [a_run(number) for number in (1, 2, 3)]
        self.steps(0, 20)
        self.assertEqual((self.github.switches, self.github.cancels), ([ME], []))

    def test_a_queue_that_is_long_only_for_the_next_run_moves_none(self):
        self.github.all = [a_run(number) for number in (1, 2, 3, 4)]
        self.steps(0, 20)
        self.assertEqual((self.github.switches, self.github.cancels), ([ME, vm.PAUSED], []))

    def test_a_long_queue_sends_new_runs_and_the_last_ones_to_github(self):
        self.github.all = [a_run(number) for number in range(1, 7)]
        self.steps(0, 20)
        self.assertEqual(self.github.switches, [ME, vm.PAUSED])
        self.assertEqual(list(self.pool.busy), [1, 2])
        # 3 waits for one run to end. 4 does too, for the other one. 5 and 6 would wait for two.
        self.assertEqual(self.github.reruns, [(5, vm.PAUSED), (6, vm.PAUSED)])
        self.assertEqual(self.github.cancels, [(5, False), (6, False), (5, True), (6, True)])
        self.assertEqual(self.pool.moving, {})
        # While anything waits here, it stays paused.
        self.github.end(1, "success")
        self.steps(22, 4)
        self.assertEqual((list(self.pool.busy), self.github.variable), ([2, 3], vm.PAUSED))
        for number in (2, 3):
            self.github.end(number, "success")
        self.steps(28, 10)
        self.assertEqual((list(self.pool.busy), self.github.variable), ([4], vm.PAUSED))
        self.steps(40, vm.GITHUB_SECONDS)
        self.assertEqual(self.github.switches, [ME, vm.PAUSED, ME])

    def test_runs_that_hang_do_not_hold_up_the_next_one(self):
        self.github.all = [a_run(number) for number in (1, 2, 3)]
        self.steps(0, 2 * vm.GITHUB_SECONDS)
        self.assertEqual(self.github.reruns, [])
        self.steps(2 * vm.GITHUB_SECONDS + 2, 20)
        self.assertEqual(self.github.reruns, [(3, vm.PAUSED)])

    def test_no_run_waits_for_a_vm_that_does_not_boot(self):
        def boot():
            raise RuntimeError("no boot")

        self.lima.boot = boot
        self.github.all = [a_run(1), a_run(2)]
        self.steps(0, vm.GITHUB_SECONDS + 20)
        self.assertEqual((list(self.pool.busy), self.github.reruns), ([1], [(2, vm.PAUSED)]))

    def test_the_measured_time_decides(self):
        # Runs that take 10 s here: a queue of four is still faster than GitHub's machines.
        self.pool.took.extend([10] * 5)
        self.github.all = [a_run(number) for number in range(1, 7)]
        self.steps(0, 4)
        self.assertEqual((self.github.switches, self.github.cancels), ([ME], []))

    def test_off_from_elsewhere_is_final(self):
        self.github.variable = None
        self.github.all = [a_run(number) for number in range(1, 7)]
        self.steps(0, 20)
        for number in range(1, 7):
            self.github.end(number, "success")
        self.steps(22, 3 * vm.GITHUB_SECONDS)
        self.assertEqual((self.github.variable, self.github.switches), (None, [ME]))

    def test_off_while_paused_is_final(self):
        self.github.all = [a_run(number) for number in range(1, 7)]
        self.steps(0, 20)
        self.github.variable = None
        for number in range(1, 7):
            self.github.end(number, "success")
        self.steps(22, 3 * vm.GITHUB_SECONDS)
        self.assertEqual((self.github.variable, self.github.switches), (None, [ME, vm.PAUSED]))

    def test_a_run_given_up_is_moved_once(self):
        self.github.all, self.github.broken, self.github.sticky = [a_run()], True, True
        self.steps(0, 60)
        self.assertEqual(self.github.reruns, [(1, vm.PAUSED)])
        # It came back asking for the pool and failed again: cancelled, not left waiting.
        self.assertEqual(self.github.find(1)["conclusion"], "cancelled")

    def test_a_moved_run_that_asks_for_the_pool_again_is_served(self):
        self.github.all, self.github.sticky = [a_run(number) for number in range(1, 6)], True
        self.steps(0, 20)
        self.assertEqual(self.github.reruns, [(5, vm.PAUSED)])
        for number in (1, 2, 3, 4):
            self.github.end(number, "success")
        self.steps(22, 4)
        self.assertEqual((list(self.pool.busy), self.github.reruns), ([5], [(5, vm.PAUSED)]))

    def test_an_older_commits_run_is_not_run_again(self):
        # It would cancel the newer commit's run.
        self.github.all = [a_run(number) for number in range(1, 6)]
        self.pool.step(0)
        self.pool.step(2)
        self.github.heads["topic"] = "d" * 40
        self.steps(4, 20)
        self.assertEqual((self.github.find(5)["status"], self.github.reruns), ("completed", []))

    def test_a_run_that_ended_by_itself_is_not_run_again(self):
        self.github.all = [a_run()]
        self.pool.move(1, 1, "a test")
        self.github.end(1, "failure")
        self.pool.step()
        self.assertEqual((self.pool.moving, self.github.cancels, self.github.reruns), ({}, [], []))

    def test_a_run_that_someone_ran_again_is_left_alone(self):
        self.github.all = [a_run(run_attempt=2)]
        self.pool.move(1, 1, "a test")
        self.pool.step()
        self.assertEqual((self.pool.moving, self.github.cancels, self.github.reruns), ({}, [], []))

    def test_a_run_that_succeeds_while_it_is_cancelled_is_not_run_again(self):
        self.github.all = [a_run()]
        self.pool.move(1, 1, "a test")
        self.pool.step()
        self.github.end(1, "success")
        self.pool.step(2)
        self.assertEqual((self.pool.moving, self.github.cancels, self.github.reruns), ({}, [(1, False)], []))

    def test_a_run_that_github_will_not_run_again_is_dropped(self):
        asked = self.refuse_reruns(100)
        self.github.all = [a_run()]
        self.pool.move(1, 1, "a test")
        self.steps(0, 120)
        self.assertEqual((len(asked), list(self.pool.moving)), (vm.RERUNS - 1, [1]))
        self.steps(122, 250)
        self.assertEqual((len(asked), self.pool.moving), (vm.RERUNS, {}))
        # It doesn't count as moved, unless its owner runs it again.
        self.assertFalse(self.close())
        self.github.find(1).update(run_attempt=2)
        self.assertTrue(self.close())

    def refuse_reruns(self, times):
        asked, rerun = [], self.github.rerun

        def refuse(run_id):
            asked.append(run_id)
            if len(asked) <= times:
                raise RuntimeError("no")
            rerun(run_id)

        self.github.rerun = refuse
        return asked

    def test_the_end_of_serve_outlasts_a_few_refused_reruns(self):
        self.github.all = [a_run()]
        self.pool.step()
        self.refuse_reruns(4)
        self.assertTrue(self.close())
        self.assertEqual(self.github.reruns, [(1, None)])

    def test_the_end_of_serve_names_a_run_that_stays_cancelled(self):
        self.github.all = [a_run()]
        self.pool.step()
        self.refuse_reruns(100)
        self.assertFalse(self.close())
        self.assertEqual(self.github.find(1)["conclusion"], "cancelled")

    def test_the_pool_stays_paused_while_a_run_waits(self):
        self.github.all = [a_run(number) for number in (1, 2, 3, 4)]
        self.steps(0, vm.GITHUB_SECONDS + 1)
        for number in (1, 2):
            self.github.end(number, "success")
        # 3 takes the booted VM. The next one boots at once here, but it is for 4.
        self.pool.step(vm.GITHUB_SECONDS + 3)
        self.assertEqual((list(self.pool.busy), self.github.variable), ([3], vm.PAUSED))
        self.pool.step(vm.GITHUB_SECONDS + 5)
        self.assertEqual(list(self.pool.busy), [3, 4])

    def test_the_pool_stays_paused_until_a_moved_run_has_its_machines(self):
        self.github.all = [a_run()]
        self.pool.move(1, 1, "a test")
        self.steps(0, 10)
        self.assertEqual(self.github.reruns, [(1, vm.PAUSED)])
        rerun_at = self.pool.paused
        self.assertGreater(rerun_at, 0)
        self.pool.step(rerun_at + vm.GITHUB_SECONDS - 1)
        self.assertEqual(self.github.variable, vm.PAUSED)
        self.pool.step(rerun_at + vm.GITHUB_SECONDS)
        self.assertEqual(self.github.variable, ME)

    def try_step(self, now):
        try:
            self.pool.step(now)
        except RuntimeError:  # As `serve` does.
            pass

    def test_an_unclear_write_is_read_back(self):
        for works in (True, False):
            with self.subTest(works=works):
                self.setUp()
                self.github.all = [a_run(number) for number in (1, 2, 3, 4)]
                self.pool.step(0)
                self.github.lost = [works]  # The pause at the next step.
                for now in (2, 4):
                    self.try_step(now)
                self.assertEqual((self.github.variable, self.pool.held), (vm.PAUSED, False))
                for number in (1, 2, 3, 4):
                    self.github.end(number, "success")
                self.github.lost = [works]  # Turning it on again.
                for now in (70, 72, 74):
                    self.try_step(now)
                self.assertEqual((self.github.variable, self.pool.on, self.pool.held), (ME, True, False))
                # It knows that it is on, so a long queue still turns it off.
                self.github.all += [a_run(number) for number in range(5, 10)]
                self.steps(76, 4)
                self.assertEqual(self.github.variable, vm.PAUSED)

    def test_off_from_elsewhere_after_an_unclear_write_is_final(self):
        self.github.all = [a_run(number) for number in (1, 2, 3, 4)]
        self.pool.step(0)
        self.github.lost = [True]
        self.try_step(2)
        self.github.variable = None
        for number in (1, 2, 3, 4):
            self.github.end(number, "success")
        self.steps(4, 3 * vm.GITHUB_SECONDS)
        self.assertEqual((self.github.variable, self.pool.on), (None, False))

    def test_the_end_of_serve_strands_no_run(self):
        self.github.all = [a_run(number) for number in (1, 2, 3)] + [a_run(4, actor={"login": "someone"})]
        self.steps(0, 4)
        self.assertTrue(self.close())
        self.assertEqual(sorted(self.github.reruns), [(1, None), (2, None), (3, None)])
        self.assertEqual((self.pool.busy, self.pool.moving), ({}, {}))
        self.assertEqual(self.github.find(4)["run_attempt"], 1)
        self.assertLess(self.now, vm.CLOSE_SECONDS)

    def test_the_end_of_serve_moves_a_run_whose_jobs_all_run(self):
        self.github.all = [a_run()]
        self.pool.step()
        self.github.waits, self.github.running = [], ["static", "lint", "test"]
        self.assertTrue(self.close())
        self.assertEqual(self.github.reruns, [(1, None)])

    def test_the_end_of_serve_waits_for_a_run_created_just_before(self):
        self.assertTrue(self.close(lambda: self.now == 10 and self.github.all.append(a_run())))
        self.assertEqual(self.github.reruns, [(1, None)])

    def test_the_end_of_serve_waits_for_a_newer_commits_run(self):
        # 2 has no jobs until 1 has ended. Then it takes a while, or it doesn't show that it has none.
        for pending in ({2}, set()):
            with self.subTest(pending=pending):
                self.setUp()
                self.github.all = [a_run(1), a_run(2, head_sha="d" * 40)]
                self.github.heads["topic"], self.github.pending = "d" * 40, {2}
                self.pool.step()
                ended = []

                def wait():
                    if not ended and self.github.find(1)["status"] == "completed":
                        ended.append(self.now)
                        if not pending:
                            self.github.pending, self.github.hosted = set(), {2}
                    if ended and self.now == ended[0] + (30 if pending else 8):
                        self.github.pending, self.github.hosted = set(), set()

                self.assertTrue(self.close(wait))
                self.assertEqual(self.github.reruns, [(2, None)])

    def test_the_end_of_serve_advises_no_rerun_after_a_newer_commit(self):
        for cancels, advice in ((True, []), (False, ["run 1 is not moved. Run `gh run cancel --force 1`"])):
            with self.subTest(cancels=cancels):
                self.setUp()
                self.github.all = [a_run()]
                self.pool.step()
                self.refuse_reruns(100)
                if not cancels:
                    self.github.cancel = lambda run_id, force: None
                said = []

                def push():  # Between two tries to run it again, so only the advice looks at the branch.
                    if self.now >= vm.CLOSE_SECONDS:
                        self.github.heads["topic"] = "d" * 40

                with mock.patch.object(vm, "log", said.append):
                    self.assertEqual(self.close(push), cancels)
                self.assertEqual([line for line in said if "gh run" in line], advice)

    def dropped(self):
        """A run that was cancelled and never run again, and that GitHub no longer lists."""
        self.setUp()
        self.github.all = [a_run()]
        self.refuse_reruns(100)
        self.pool.move(1, 1, "a test")
        self.steps(0, 400)
        self.assertEqual(self.pool.left, {1: 1})
        self.github.all.append(a_run(2))
        self.github.end(2, "success")
        self.github.page = 1
        self.github.cancels.clear()

    def test_the_end_of_serve_leaves_alone_a_dropped_run_that_is_settled(self):
        again = {"run_attempt": 2, "status": "in_progress", "conclusion": None}
        for run in (a_run(1, **again), DELETED):
            with self.subTest(run=run):
                self.dropped()
                self.github.run = lambda run_id, run=run: run
                said = []
                with mock.patch.object(vm, "log", said.append):
                    self.assertTrue(self.close())
                self.assertEqual([line for line in said if "gh run" in line], [])
                self.assertEqual(self.github.cancels, [])

    def test_a_deleted_run_ends_its_move_and_gives_its_vm_back(self):
        self.github.all = [a_run()]
        self.pool.step(0)
        self.github.all, self.github.run = [], lambda run_id: DELETED
        self.pool.step(2)
        self.assertEqual((self.pool.busy, self.lima.alive), ({}, {"vm2"}))
        self.pool.move(1, 1, "a test")
        self.pool.step(4)
        self.assertEqual((self.pool.moving, self.pool.left, self.github.cancels), ({}, {}, []))

    def test_a_dropped_run_does_not_count_after_a_newer_commit(self):
        self.github.all = [a_run()]
        self.refuse_reruns(100)
        self.pool.move(1, 1, "a test")
        self.steps(0, 400)
        self.assertEqual(self.pool.left, {1: 1})
        self.github.heads["topic"] = "d" * 40
        self.assertTrue(self.close())

    def test_the_end_of_serve_says_what_to_run(self):
        for cancels, answers, advice in (
            (True, True, "`gh run rerun 1`"),
            (False, True, "`gh run cancel --force 1`, then `gh run rerun 1`"),
            (True, False, "`gh run cancel --force 1`, then `gh run rerun 1`, unless its branch has a newer commit"),
        ):
            with self.subTest(cancels=cancels, answers=answers):
                self.setUp()
                self.github.all = [a_run()]
                self.pool.step()
                self.refuse_reruns(100)
                if not cancels:
                    self.github.cancel = lambda run_id, force: None
                if not answers:
                    self.github.run = mock.Mock(side_effect=RuntimeError("no answer"))
                said = []
                with mock.patch.object(vm, "log", said.append):
                    self.assertFalse(self.close())
                self.assertIn(f"run 1 is not moved. Run {advice}", said)

    def test_the_end_of_serve_turns_the_pool_off_before_it_runs_anything_again(self):
        self.github.all, self.github.lost = [a_run()], [False] * 5
        self.pool.step()
        self.assertTrue(self.close())
        self.assertEqual((self.github.variable, self.github.reruns), (None, [(1, None)]))

    def test_the_end_of_serve_does_not_wait_for_ever(self):
        self.github.all = [a_run()]
        self.pool.step()
        self.github.cancel = lambda run_id, force: None
        self.assertFalse(self.close())
        self.assertEqual((list(self.pool.moving), self.github.reruns), ([1], []))
        self.assertLessEqual(self.now, 4 + vm.CLOSE_SECONDS + vm.POLL_SECONDS)

    def test_the_end_of_serve_says_that_the_pool_is_still_on(self):
        self.github.lost = [False] * 100
        self.assertFalse(self.close())
        self.assertEqual(self.github.variable, ME)

    def close(self, wait=lambda: None):
        self.now = 4

        def sleep(seconds):
            self.now += seconds
            wait()

        return self.pool.close(lambda: self.now, sleep)

    def serve(self, lima, stop_when):
        """The whole of `serve`, on a clock that moves when it is read. `stop_when` gets the Ctrl-C."""
        self.now, handlers = 0, {}

        def clock():
            self.now += 1
            return self.now

        def sleep(seconds):
            self.now += seconds

        with (
            mock.patch.object(vm, "POLL_SECONDS", 0),
            mock.patch.object(vm, "on_a_thread", lambda work: work()),
            mock.patch.object(vm.signal, "signal", handlers.__setitem__),
            mock.patch.object(sys, "stdout", io.StringIO()),
        ):
            stop_when(lambda: handlers[vm.signal.SIGHUP]())
            vm.serve(self.github, lima, ME, clock, sleep)

    def test_closing_the_terminal_ends_serve_properly(self):
        class ClosedTerminal:
            def write(self, _):
                raise OSError(5, "Input/output error")

            flush = write

        def stop_when(stop):
            def runner(run, job):  # The terminal goes away while a run starts.
                stop()
                sys.stdout = ClosedTerminal()
                return f"config-{job}"

            self.github.runner = runner

        self.github.all, lima = [a_run()], FakeLima()
        with mock.patch.object(vm, "log", real_log):
            self.serve(lima, stop_when)
        self.assertEqual((self.github.variable, self.github.reruns, lima.alive), (None, [(1, None)], set()))

    def test_serve_turns_the_pool_on_once_a_vm_has_booted(self):
        self.github.switches.clear()

        def stop_when(stop):
            switch = self.github.switch

            def switched(value):
                self.assertTrue(value != ME or lima.booted)
                switch(value)
                if value == ME:
                    stop()

            self.github.switch = switched

        lima = FakeLima()
        self.serve(lima, stop_when)
        self.assertEqual(self.github.switches, [vm.PAUSED, ME, None])

    def test_serve_without_a_vm_turns_off_what_a_killed_one_left_on(self):
        self.github.all, self.github.variable = [a_run()], ME
        self.github.switches.clear()
        lima, boots = FakeLima(), []

        def stop_when(stop):
            rerun = self.github.rerun

            def boot():
                boots.append(1)
                if len(boots) > 1000:
                    stop()
                raise RuntimeError("no boot")

            def moved(run_id):
                rerun(run_id)
                stop()

            lima.boot, self.github.rerun = boot, moved

        self.serve(lima, stop_when)
        self.assertEqual(self.github.reruns, [(1, vm.PAUSED)])
        self.assertEqual(self.github.switches, [vm.PAUSED, None])

    def catch_up(self, failed):
        """`serve`, while catching up with main fails these checks and a run comes in."""
        lima, self.github.main_at = FakeLima(), "b" * 40

        def stop_when(stop):
            def build(commit, fresh):
                self.github.all = [a_run()]
                error = vm.Unsafe("the new one", failed)
                lima.reason = None if error.offline else str(error)  # As Lima.check does.
                raise error

            def start_jobs(name, configs):
                stop()

            def rerun(run_id):  # Moved instead of served: end here too.
                again(run_id)
                stop()

            again, self.github.rerun = self.github.rerun, rerun
            lima.build, lima.start_jobs = build, start_jobs

        self.github.switches.clear()
        self.serve(lima, stop_when)

    def test_serve_takes_no_job_after_a_failed_firewall_check(self):
        for failed in (["B"], ["H"], ["A", "D", "G"]):
            with self.subTest(failed=failed):
                self.setUp()
                with self.assertRaises(SystemExit) as ended:
                    self.catch_up(failed)
                self.assertEqual((self.github.made, self.github.variable), ([], None))
                self.assertEqual(self.github.reruns, [(1, None)])
                self.assertIn(f"the new one failed firewall check {', '.join(failed)}. ", ended.exception.code)
                self.assertIn("`scripts/ci/vm.py check`", ended.exception.code)

    def test_serve_goes_on_when_only_the_network_is_down(self):
        for failed in (["A"], ["D"], ["A", "D"]):
            with self.subTest(failed=failed):
                self.setUp()
                self.catch_up(failed)
                self.assertEqual(len(self.github.made), 3)

    def test_serve_does_not_start_after_a_failed_firewall_check(self):
        # A killed `serve` left the pool on, and a run waits.
        self.github.all, self.github.variable = [a_run()], ME
        self.github.switches.clear()
        lima = FakeLima()
        lima.reason, booted = "it failed firewall check B", []

        def stop_when(stop):
            lima.boot = lambda: (booted.append(1), stop())

        with self.assertRaisesRegex(SystemExit, "it failed firewall check B"):
            self.serve(lima, stop_when)
        self.assertEqual((booted, self.github.made), ([], []))
        self.assertEqual((self.github.switches, self.github.reruns), ([vm.PAUSED, None], [(1, None)]))

    def test_serve_that_leaves_the_pool_on_exits_with_1(self):
        def stop_when(stop):
            runs = self.github.runs

            def listed():
                self.github.lost = [False] * 1000
                stop()
                return runs()

            self.github.runs = listed

        with self.assertRaises(SystemExit) as ended:
            self.serve(FakeLima(), stop_when)
        self.assertEqual(ended.exception.code, 1)


class Answers(unittest.TestCase):
    """The GitHub class, on a `get` that fails."""

    def test_only_a_run_that_is_gone_counts_as_deleted(self):
        github = vm.GitHub(REPO, ME)
        github.get = mock.Mock(side_effect=RuntimeError("GET actions/runs/1: HTTP 404 gh: Not Found"))
        self.assertEqual(github.run(1), DELETED)
        github.get = mock.Mock(side_effect=RuntimeError("GET actions/runs/1: HTTP 502 "))
        with self.assertRaises(RuntimeError):
            github.run(1)


class VM:
    """Answers the firewall checks' commands the way a VM does. `broken` names what is wrong with it."""

    def __init__(self, broken=""):
        self.broken, self.refused, self.route, self.neighbor = broken, 5, False, False

    def __call__(self, *command):
        job = command[:3] == ("sudo", "-u", "runner")
        command = command[4:] if job else command
        line = " ".join(command)
        if command[0] == "curl":
            return self.curl(command[-1], job)
        if line == "sudo -n true":
            return "" if self.broken == "root" else "sudo: a password is required"
        if line == "/usr/sbin/nft flush ruleset":
            return "" if self.broken == "flush" else "Error: Could not process rule: Operation not permitted"
        if line == "sudo nft list chain inet jobs output":
            return self.rules()
        if line.startswith("sudo ip -6 route"):
            self.route = self.broken != "no route"
        elif line.startswith("sudo ip -6 neigh"):
            self.neighbor = True
        else:
            raise AssertionError(line)
        return ""

    def rules(self):
        counter = f"meta nfproto ipv6 counter packets {self.refused} bytes 1 reject with icmpv6 port-unreachable\n"
        return (
            "table inet jobs {\nmeta skuid != 1001 accept\n" + counter * (self.broken != "no IPv6 rule")
            + "ip daddr { 10.0.0.0/8 } reject\n" * (self.broken != "no IPv4 rule") + "}"
        )

    def curl(self, url, job):
        refused, lost = "curl: (7) Failed to connect\n000", "curl: (28) Connection timed out\n000"
        if url.startswith("http://192.168.5.2:"):
            if self.broken == "no listener" or job and self.broken != "no IPv4 rule":
                return refused
            connection = http.client.HTTPConnection("127.0.0.1", int(url.split(":")[2].strip("/")))
            connection.request("GET", "/")
            status = connection.getresponse().status
            connection.close()
            return str(status)
        if url == "https://github.com/":
            return refused if self.broken == "offline" else "200"
        if url == "http://10.255.255.1/":
            return lost if self.broken == "no IPv4 rule" else refused
        if not self.route:
            self.refused += 1  # Something else's packet.
            return refused
        if not self.neighbor:  # The kernel looks for it, the rule refuses that, and curl sees a refusal.
            self.refused += 3
            return refused
        if not job or self.broken in ("no IPv6 rule", "an exception for IPv6"):
            self.refused += 3  # Something else's packets.
            return lost
        self.refused += self.broken != "refused elsewhere"
        return refused


class Firewall(unittest.TestCase):
    def test_a_good_firewall_passes(self):
        self.assertEqual(vm.firewall(VM()), [])

    def test_each_fault_fails_its_checks(self):
        for broken, failed in (
            ("no listener", ["A"]),
            ("no IPv4 rule", ["B", "C", "G"]),
            ("offline", ["D"]),
            ("root", ["E"]),
            ("flush", ["F"]),
            ("no IPv6 rule", ["G", "H"]),
            ("an exception for IPv6", ["H"]),
            ("no route", ["H"]),
            ("refused elsewhere", ["H"]),
        ):
            with self.subTest(broken):
                self.assertEqual(vm.firewall(VM(broken)), failed)


class Bake(unittest.TestCase):
    """`build` and `check`, on a `limactl` that only keeps a list of VMs."""

    OLD, NEW = "ci-repo-base-" + "a" * 12, "ci-repo-base-" + "b" * 12

    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.lima, self.vms = vm.Lima(REPO, ME), {self.OLD}
        self.lima.state = Path(scratch.name)
        (self.lima.state / "base").write_text(self.OLD + "\n")
        self.used = []  # The base in use and the VM, at the time of each check.
        self.source = {}  # clone -> what it is a clone of

        def ctl(*args, **_):
            if args[0] == "clone":
                self.vms.add(args[3])
                self.source[args[3]] = args[2]
            elif args[0] == "start" and "--name" in args:
                self.vms.add(args[args.index("--name") + 1])
            elif args[0] == "delete":
                self.vms.remove(args[2])
            return types.SimpleNamespace(stdout="\n".join(self.vms))

        self.lima.ctl, self.lima.script = ctl, lambda *_, **__: None
        self.lima.delete = self.vms.discard
        self.lima.answer = VM()

    def build(self, answer, commit="b", fresh=True):
        self.lima.answer = lambda name, *command: (self.used.append((self.lima.base(), name)), answer(*command))[1]
        self.lima.build(commit * 40, fresh)

    def test_a_base_that_passes_replaces_the_last_one(self):
        for fresh in (True, False):
            with self.subTest(fresh=fresh):
                self.setUp()
                self.build(VM(), fresh=fresh)
                self.assertEqual((self.lima.base(), self.vms), (self.NEW, {self.NEW}))
                # Every check ran in a clone, while the last one was still in use.
                self.assertEqual({base for base, _ in self.used}, {self.OLD})
                self.assertEqual({self.source[name] for _, name in self.used}, {self.NEW})

    def test_a_base_that_fails_a_check_is_not_used(self):
        for fresh in (True, False):
            with self.subTest(fresh=fresh):
                self.setUp()
                with self.assertRaisesRegex(vm.Unsafe, f"{self.NEW} failed firewall check H$"):
                    self.build(VM("an exception for IPv6"), fresh=fresh)
                self.assertEqual((self.lima.base(), self.vms), (self.OLD, {self.OLD}))

    def test_a_crash_in_the_middle_leaves_the_last_base(self):
        for error in (KeyboardInterrupt, vm.subprocess.TimeoutExpired("limactl", 60)):
            with self.subTest(error=error):
                self.setUp()
                with self.assertRaises((KeyboardInterrupt, vm.subprocess.TimeoutExpired)):
                    self.build(mock.Mock(side_effect=error))
                self.assertEqual((self.lima.base(), self.vms), (self.OLD, {self.OLD}))

    def test_without_a_last_base(self):
        for broken, base in (("root", None), ("", self.NEW)):
            with self.subTest(broken=broken):
                self.setUp()
                (self.lima.state / "base").unlink()
                self.vms.clear()
                try:
                    self.build(VM(broken))
                except vm.Unsafe:
                    self.assertIsNone(base)
                self.assertEqual((self.lima.base(), self.vms), (base, {base} - {None}))

    def answer_as(self, machine):
        self.lima.answer = lambda name, *command: machine(*command)

    def again(self):
        """Another `vm.py` on the same Mac."""
        lima = vm.Lima(REPO, ME)
        lima.state = self.lima.state
        return lima

    def test_a_failed_check_is_remembered_until_one_passes(self):
        for broken, unsafe in (("offline", None), ("no listener", None), ("root", f"{self.NEW} failed firewall check E")):
            with self.subTest(broken=broken):
                self.setUp()
                with self.assertRaises(vm.Unsafe):
                    self.build(VM(broken))
                self.assertEqual((self.lima.unsafe(), self.again().unsafe()), (unsafe, unsafe))
                # A check that says nothing about the firewall doesn't clear it.
                self.answer_as(VM("offline"))
                with self.assertRaises(vm.Unsafe):
                    self.lima.check(self.OLD)
                self.assertEqual((self.lima.unsafe(), self.again().unsafe()), (unsafe, unsafe))
                self.answer_as(VM())
                self.lima.check(self.OLD)
                self.assertEqual((self.lima.unsafe(), self.again().unsafe()), (None, None))

    def test_a_failed_check_counts_even_if_it_cannot_be_written(self):
        (self.lima.state / "unsafe").mkdir()
        with self.assertRaises(OSError):
            self.build(VM("root"))
        self.assertIn("check E", self.lima.unsafe())

    def test_a_failed_check_counts_even_if_the_rest_is_cut_off(self):
        machine = VM("no IPv4 rule")

        def answer(*command):
            if command[-1] == "https://github.com/":  # D, after B and C.
                raise KeyboardInterrupt
            return machine(*command)

        with self.assertRaises(KeyboardInterrupt):
            self.build(answer)
        self.assertEqual(self.again().unsafe(), f"{self.NEW} failed firewall check B, C")

    def test_an_empty_mark_counts(self):
        (self.lima.state / "unsafe").touch()
        self.assertTrue(self.lima.unsafe())

    def test_a_bake_clears_the_mark_only_after_the_switch(self):
        self.answer_as(VM("root"))
        with self.assertRaises(vm.Unsafe):
            self.lima.check(self.OLD)
        (self.lima.state / "base.new").mkdir()  # The switch fails.
        with self.assertRaises(OSError):
            self.build(VM())
        marked = f"{self.OLD} failed firewall check E"
        self.assertEqual((self.lima.base(), self.lima.unsafe(), self.again().unsafe()), (self.OLD, marked, marked))
        (self.lima.state / "base.new").rmdir()
        self.build(VM())
        self.assertEqual((self.lima.base(), self.lima.unsafe(), self.again().unsafe()), (self.NEW, None, None))

    def test_ctrl_c_does_not_reach_a_check(self):
        # The terminal sends it to every process in the group of `serve`.
        limactl = self.lima.state / "limactl"
        limactl.write_text(f"#!{sys.executable}\nimport os\nprint(os.getpgrp())\n")
        limactl.chmod(0o755)
        with mock.patch.dict(os.environ, {"PATH": f"{self.lima.state}:{os.environ['PATH']}"}):
            group = vm.Lima(REPO, ME).answer("a VM", "true")
        self.assertNotEqual(int(group), os.getpgrp())

    def bake(self, free, answer=None):
        self.answer_as(answer or VM())
        github = types.SimpleNamespace(main=lambda: "b" * 40)
        with mock.patch.object(vm.shutil, "disk_usage", lambda _: types.SimpleNamespace(free=free(self.vms) * 1e9)):
            vm.bake(github, self.lima)

    def test_a_bake_deletes_what_a_killed_one_left_first(self):
        left = {"ci-repo-base-" + "c" * 12, "ci-repo-job-1-1"}
        self.vms |= left | {"other"}
        # There is only room once they are gone.
        self.bake(lambda vms: 12 if vms & left else 27)
        self.assertEqual((self.lima.base(), self.vms), (self.NEW, {self.NEW, "other"}))

    def test_a_bake_needs_room(self):
        with self.assertRaisesRegex(SystemExit, r"19\.9 GB .* needs 20 GB"):
            self.bake(lambda _: 19.94)
        self.assertEqual((self.lima.base(), self.vms, self.source), (self.OLD, {self.OLD}, {}))
        self.bake(lambda _: 20)
        self.assertEqual(self.lima.base(), self.NEW)

    def test_a_bake_that_fails_says_what_to_do(self):
        for broken, resume in (("root", True), ("offline", False)):
            with self.subTest(broken=broken):
                self.setUp()
                with self.assertRaises(SystemExit) as ended:
                    self.bake(lambda _: 40, VM(broken))
                self.assertIn(f"Still the current one: {self.OLD}", ended.exception.code)
                self.assertEqual("`scripts/ci/vm.py check`" in ended.exception.code, resume)

    def test_the_same_commit_again_keeps_the_last_base_until_the_end(self):
        with self.assertRaises(vm.Unsafe):
            self.build(VM("flush"), commit="a")
        self.assertEqual((self.lima.base(), self.vms), (self.OLD, {self.OLD}))
        self.build(VM(), commit="a")
        self.assertEqual((self.lima.base(), self.vms), (self.OLD + "-2", {self.OLD + "-2"}))
        self.assertEqual(self.lima.commit(), "a" * 12)
        self.build(VM(), commit="a")
        self.assertEqual((self.lima.base(), self.vms), (self.OLD, {self.OLD}))


class Machines(unittest.TestCase):
    """The Lima class, on a `limactl` that records what it is asked."""

    def setUp(self):
        self.lima, self.calls, self.listed = vm.Lima(REPO, ME), [], []

        def ctl(*args, **_):
            self.calls.append(args[0])
            if args[0] == "start":
                raise RuntimeError("no boot")
            return types.SimpleNamespace(stdout="\n".join(self.listed))

        self.lima.ctl, self.lima.base = ctl, lambda: "ci-repo-base-" + "a" * 12
        self.lima.delete = lambda name: self.calls.append(("delete", name))

    def test_a_clone_that_does_not_boot_is_deleted(self):
        with self.assertRaises(RuntimeError):
            self.lima.boot()
        self.assertEqual(self.calls[:2], ["clone", "start"])
        self.assertEqual(self.calls[2][0], "delete")

    def test_clear_leaves_the_base_and_other_projects(self):
        self.listed = ["ci-repo-base-" + "a" * 12, "ci-repo-base-" + "b" * 12, "ci-repo-job-1-2", "ci-repo-two-job-1-2", "other"]
        self.lima.clear()
        self.assertEqual(self.calls[1:], [("delete", "ci-repo-base-" + "b" * 12), ("delete", "ci-repo-job-1-2")])


class Workflow(unittest.TestCase):
    def test_ci_yml_asks_for_the_labels_that_vm_py_registers(self):
        text = (path.parents[2] / vm.WORKFLOW).read_text()
        self.assertEqual(
            re.findall(r"format\('vm-\{0\}-\{1\}-(\w+)', github\.run_id, github\.run_attempt\)", text), list(vm.JOBS)
        )
        # Every job that can reach the pool has the whole condition.
        guard = (
            "vars.LINUX_VM_POOL && vars.LINUX_VM_POOL == github.event.pull_request.user.login"
            " && vars.LINUX_VM_POOL == github.actor && vars.LINUX_VM_POOL == github.triggering_actor"
            " && github.event.pull_request.head.repo.full_name == github.repository && format("
        )
        self.assertEqual(text.count(guard), len(vm.JOBS))
        self.assertEqual(text.count("LINUX_VM_POOL"), 4 * len(vm.JOBS))
        # ci.yml must never take the paused value for someone's login.
        self.assertIsNone(re.fullmatch(r"[A-Za-z0-9-]+", vm.PAUSED))


unittest.main(argv=["vm.py"], verbosity=0)
E

# The firewall refuses `runner` all IPv6, before any rule that could accept it.
rule=$(awk '/^    meta skuid != runner accept$/ { on = 1; next } on && /^  }$/ { exit } on' "$here/../../ci/vm/provision.sh" | sed -n 2p)
[[ "$rule" == '    meta nfproto ipv6 counter reject' ]] || fail "provision.sh must refuse the runner account all IPv6"

# What provision.sh writes into the VM: the hook, and what starts the runners.
awk '/\/job-started.sh <<H$/ { on = 1; next } on && /^H$/ { exit } on' "$here/../../ci/vm/provision.sh" >"$tmp/body"
[[ -s "$tmp/body" ]] || fail "no job-started.sh in provision.sh"
{ echo 'repo=home/repo login=me; cat <<H'; cat "$tmp/body"; echo H; } >"$tmp/write"
grep -q 'kill -KILL -1;' "$tmp/body" || fail "job-started.sh must kill the runners: a failed hook doesn't stop a job"
bash "$tmp/write" | sed "s|/usr/bin/jq|$(command -v jq)|; s/kill -KILL -1/echo killed/" >"$tmp/job-started.sh"
event() { printf '{"repository":{"full_name":"home/repo"},"sender":{"login":"%s"},"pull_request":{"user":{"login":"%s"},"head":{"repo":{"full_name":"%s"}}}}' "$@" >"$tmp/event"; }
started() { GITHUB_EVENT_PATH="$tmp/event" bash "$tmp/job-started.sh" >"$tmp/out"; }
event me me home/repo
started || fail "job-started refused the owner's pull request"
for who in "me me someone/repo" "me someone home/repo" "someone me home/repo" push; do
  read -r -a args <<<"$who"
  if [[ $who == push ]]; then echo '{"ref":"refs/heads/main"}' >"$tmp/event"; else event "${args[@]}"; fi
  if started; then fail "job-started let through: $who"; fi
  grep -q '^::error' "$tmp/out" || fail "job-started gave no reason"
  grep -qx killed "$tmp/out" || fail "job-started didn't kill the runners: $who"
done

# start-jobs gives a runner the tools' PATH and a hook that the runner accepts: it takes .sh, not a bare name.
awk "/\/start-jobs <<'H'\$/ { on = 1; next } on && /^H\$/ { exit } on" "$here/../../ci/vm/provision.sh" |
  sed "s|/home/runner|$tmp/home|g; s/setsid //" >"$tmp/start-jobs"
mkdir -p "$tmp/home/lint"
# shellcheck disable=SC2016 # Expands when the fake runner runs.
printf '#!/bin/bash\necho "$ACTIONS_RUNNER_HOOK_JOB_STARTED $2 $PATH" >"%s"\n' "$tmp/ran.new" >"$tmp/home/lint/run.sh"
echo "mv '$tmp/ran.new' '$tmp/ran'" >>"$tmp/home/lint/run.sh"
chmod +x "$tmp/home/lint/run.sh"
echo "lint a-config" | bash "$tmp/start-jobs"
for _ in $(seq 100); do [[ -e "$tmp/ran" ]] && break; sleep 0.05; done
read -r hook config path <"$tmp/ran"
[[ $hook == /usr/local/lib/ci-vm/job-started.sh && $config == a-config ]] || fail "start-jobs: $hook $config"
grep -qF "cat >$hook <<H" "$here/../../ci/vm/provision.sh" || fail "provision.sh doesn't write $hook"
[[ $path == "$tmp/home/.cargo/bin:$tmp/home/.local/bin:"* ]] || fail "start-jobs: PATH is $path"

# The pins are the VM's: nothing to install. A changed pin installs once.
mkdir -p "$tmp/repo/scripts/ci" "$tmp/repo/ci"
cp "$here/vm-tools.sh" "$tmp/repo/scripts/ci/"
touch "$tmp/repo/rust-toolchain.toml" "$tmp/repo/ci/tools.txt" "$tmp/repo/ci/tools.sha256"
printf '#!/bin/sh\necho "$@" >>"%s/installs"\n' "$tmp" >"$tmp/repo/scripts/cloud-env-setup.sh"
chmod +x "$tmp/repo/scripts/cloud-env-setup.sh"
if command -v flock >/dev/null && command -v sha256sum >/dev/null; then
  tools() { VM_TOOLS_STAMP="$tmp/stamp" "$tmp/repo/scripts/ci/vm-tools.sh" "$@"; }
  tools --stamp && tools
  [[ ! -e "$tmp/installs" ]] || fail "vm-tools installed pins the VM has"
  echo new >"$tmp/repo/ci/tools.txt"
  tools && tools
  [[ "$(cat "$tmp/installs")" == "--strict --no-warm" ]] || fail "vm-tools: a changed pin should install once"
else
  echo "vm-tools.sh: skipped (needs flock and sha256sum)"
fi
echo "vm.py: ok"
