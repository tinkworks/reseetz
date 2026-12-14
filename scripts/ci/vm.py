#!/usr/bin/env python3
"""Run your own pull requests' fast checks in throwaway Linux VMs on this Mac (docs/ci.md).

    scripts/ci/vm.py bake      build the base VM: tools, a runner per job, main's build (minutes).
                               It replaces the last one only if it passes `check`
    scripts/ci/vm.py check     test the base's firewall in a clone: no job may reach this Mac
    scripts/ci/vm.py serve     serve jobs until Ctrl-C: turns the pool on, off while its
                               queue is long, and off when it ends
    scripts/ci/vm.py off       turn the pool off from anywhere; new runs use GitHub's machines
    scripts/ci/vm.py status    the base, the VMs, and whether the pool is on
    scripts/ci/vm.py bench     time the pull request jobs' commands in a clone, without GitHub
    scripts/ci/vm.py delete    delete every VM of the pool, the base included

One VM serves one run of ci.yml and is deleted when the run ends. A job gets a just-in-time runner,
good for that job, once it waits for one and its run passed `trusted`: a pull request from a branch
of this repository, started by you. Runs are served in the order they came. One that would wait
longer than GitHub's machines take is cancelled and run again there. The VM mounts nothing of the
Mac, and a job has no root in it. Needs Lima, and `gh` signed in as an admin of the repository.
"""

import argparse
import fcntl
import heapq
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import threading
import time
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from itertools import count
from pathlib import Path
from statistics import median
from urllib.parse import quote

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ".github/workflows/ci.yml"
# ci.yml's jobs that run on pull requests; each has its directory in the base (ci/vm/warm.sh).
JOBS = ("static", "lint", "cross", "semver", "test", "ci")
VARIABLE = "LINUX_VM_POOL"
# The variable while `serve` sends new runs to GitHub's machines. No login has parentheses, so ci.yml
# takes it as off. It isn't deleted: that is what `off` does, and `serve` must not undo that.
PAUSED = "(paused)"
MAX_RUNS = 2  # VMs running jobs at once, each 8 CPUs and 12 GiB; one more waits, booted.
POLL_SECONDS = 2
RUN_SECONDS = 1800  # A run still going after this has lost its runners: give its VM to another.
TRIES = 3  # VMs for one attempt of a run, and failures to start jobs in one VM.
BUILD_SECONDS = 1800  # For each step of building a base; the first downloads the Ubuntu image.
GITHUB_SECONDS = 55  # A pull request on GitHub's machines (docs/benchmarks.md, C22).
CANCEL_SECONDS = 5  # Between two requests to cancel a run.
RERUNS = 6  # Requests to run it again, 5 s apart at first, then twice as long each time.
SETTLE_SECONDS = 10  # At the end, how long to watch for runs that still ask for a VM.
CLOSE_SECONDS = 90  # At the end, how long to try to move the runs that are left.
BAKE_GB = 20  # Free disk space to start a bake with: an image is 7.5 GB, and the last one stays until the end.
REFRESH_SECONDS = 600  # At most this often, the base catches up with main while nothing runs.
COMPILE_SLOT = ROOT / ".claude/skills/dogfood/compile-slot"


def log(message):
    try:
        print(time.strftime("%H:%M:%S"), message, flush=True)
    except OSError:  # The terminal was closed. `serve` still has runs to move and VMs to delete.
        pass


def trusted(run, repo, login):
    """May this workflow run's code run on this Mac? Everything here is GitHub's word, not the run's."""
    return (
        run["event"] == "pull_request"
        and run["path"].split("@")[0] == WORKFLOW
        and run["repository"]["full_name"] == repo
        and (run["head_repository"] or {}).get("full_name") == repo
        and run["actor"]["login"] == login
        and run["triggering_actor"]["login"] == login
    )


def label(run, job):
    """ci.yml's `runs-on` builds the same string."""
    return f"vm-{run['id']}-{run['run_attempt']}-{job}"


def waiting(run, jobs):
    """The jobs of this attempt that wait for a runner of ours: none if the pool was off. Some may
    not be in JOBS, when the run is from a commit whose ci.yml had other jobs."""
    ours = label(run, "")
    labels = [name for job in jobs if job["status"] == "queued" for name in job["labels"]]
    asked = {name.removeprefix(ours) for name in labels if name.startswith(ours)}
    return [job for job in JOBS if job in asked] + sorted(asked.difference(JOBS))


class GitHub:
    def __init__(self, repo, login):
        self.repo, self.login = repo, login
        self.seen = {}  # path -> (ETag, answer). An unchanged answer costs no rate limit.

    def get(self, path):
        etag, old = self.seen.get(path, (None, None))
        command = ["gh", "api", "-i", f"repos/{self.repo}/{path}"]
        if etag:
            command += ["-H", f"If-None-Match: {etag}"]
        # gh exits 1 on a 304, which is the usual answer here.
        done = subprocess.run(command, capture_output=True, text=True, timeout=30)
        head, _, body = done.stdout.replace("\r\n", "\n").partition("\n\n")
        status = head.split(" ", 2)[1] if head.startswith("HTTP/") else "none"
        if status == "304":
            return old
        if status != "200":
            raise RuntimeError(f"GET {path}: HTTP {status} {done.stderr.strip()}")
        answer = json.loads(body)
        found = re.search(r"(?im)^etag: *(.+)$", head)
        if found:
            self.seen[path] = (found.group(1), answer)
        return answer

    def runs(self):
        name = WORKFLOW.rsplit("/", 1)[1]
        query = f"event=pull_request&actor={self.login}&per_page=50"
        return self.get(f"actions/workflows/{name}/runs?{query}")["workflow_runs"]

    def jobs(self, run):
        return self.get(f"actions/runs/{run['id']}/attempts/{run['run_attempt']}/jobs?per_page=100")["jobs"]

    def run(self, run_id):
        try:
            return self.get(f"actions/runs/{run_id}")
        except RuntimeError as error:
            if "HTTP 404" not in str(error):
                raise
            return {"id": run_id, "run_attempt": None, "status": "completed", "conclusion": "deleted"}

    def main(self):
        return self.get("commits/main")["sha"]

    def head(self, branch):
        """The branch's commit, or None if the branch is gone."""
        refs = self.get(f"git/matching-refs/heads/{quote(branch)}")
        return next((ref["object"]["sha"] for ref in refs if ref["ref"] == f"refs/heads/{branch}"), None)

    def post(self, path):
        done = subprocess.run(
            ["gh", "api", "-X", "POST", f"repos/{self.repo}/{path}"], capture_output=True, text=True, timeout=30
        )
        if done.returncode:
            raise RuntimeError(f"POST {path}: {done.stderr.strip()}")

    def cancel(self, run_id, force):
        self.post(f"actions/runs/{run_id}/{'force-cancel' if force else 'cancel'}")

    def rerun(self, run_id):
        self.post(f"actions/runs/{run_id}/rerun")

    def runner(self, run, job):
        """A just-in-time runner: one job, then GitHub forgets it. Returns its config."""
        name = label(run, job)
        body = {"name": name, "runner_group_id": 1, "labels": [name], "work_folder": "_work"}
        done = subprocess.run(
            ["gh", "api", f"repos/{self.repo}/actions/runners/generate-jitconfig", "--input", "-"],
            input=json.dumps(body), capture_output=True, text=True, timeout=30,
        )
        if done.returncode:
            raise RuntimeError(f"runner for {name}: {done.stderr.strip()}")
        return json.loads(done.stdout)["encoded_jit_config"]

    def forget(self, run_id=None, jobs=JOBS):
        """Remove the runners of a run (or only of some jobs), or of every run, that got no job. Asks GitHub which there are:
        a registration that failed here may have worked there."""
        ours = re.compile(rf"vm-{run_id or '[0-9]+'}-[0-9]+-({'|'.join(jobs)})")
        try:
            for runner in self.get("actions/runners?per_page=100")["runners"]:
                if ours.fullmatch(runner["name"]):
                    subprocess.run(
                        ["gh", "api", "-X", "DELETE", f"repos/{self.repo}/actions/runners/{runner['id']}"],
                        capture_output=True, timeout=30,
                    )
        except Exception as error:  # GitHub drops an unused just-in-time runner by itself, later.
            log(f"runners of run {run_id or 'any'} not removed: {error}")

    def switch(self, value):
        """Set the variable: the login whose pull requests ci.yml sends to the pool, or PAUSED. None deletes it."""
        if value:
            subprocess.run(
                ["gh", "variable", "set", VARIABLE, "-R", self.repo, "--body", value],
                check=True, capture_output=True, timeout=30,
            )
            return
        done = subprocess.run(
            ["gh", "variable", "delete", VARIABLE, "-R", self.repo], capture_output=True, text=True, timeout=30
        )
        if done.returncode and not self.absent(done):
            raise RuntimeError(f"{VARIABLE} is still set, so new runs wait for the pool: {done.stderr.strip()}")

    def switched(self):
        done = subprocess.run(
            ["gh", "variable", "get", VARIABLE, "-R", self.repo], capture_output=True, text=True, timeout=30
        )
        if done.returncode and not self.absent(done):
            raise RuntimeError(f"{VARIABLE} not read: {done.stderr.strip()}")
        return done.stdout.strip() or None

    @staticmethod
    def absent(done):
        return "404" in done.stderr or "not found" in done.stderr.lower()


class Listener:
    """A web server on this Mac's localhost that counts its requests."""

    def __enter__(self):
        listener, self.hits = self, 0

        class Answer(BaseHTTPRequestHandler):
            def do_GET(self):
                listener.hits += 1
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Answer)
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, args=(0.05,), daemon=True).start()
        return self

    def __exit__(self, *_):
        self.server.shutdown()
        self.server.server_close()


class Unsafe(RuntimeError):
    """A base whose firewall failed a check."""

    def __init__(self, base, failed):
        super().__init__(f"{base} failed firewall check {', '.join(failed)}")
        # A and D fail too when the network is down. After any other, a job may reach this Mac.
        self.offline = set(failed) <= {"A", "D"}


RESUME = "Find the cause, then run `scripts/ci/vm.py check`: once it passes, `serve` starts again"


def firewall(run, failing=lambda failed: None):
    """Test the firewall of ci/vm/provision.sh in a running VM, as the account that runs the jobs.
    `run` runs a command there as the admin account and returns what it prints. Returns the letters
    of the checks that failed; `failing` gets those so far at each failure."""
    job, failed = ("sudo", "-u", "runner", "-H"), []

    def get(url, *account):
        return run(*account, "curl", "-sS", "-m", "5", "-o", "/dev/null", "-w", "%{http_code}\n", url)

    def rules():
        return run("sudo", "nft", "list", "chain", "inet", "jobs", "output")

    def refused():
        """How many packets the IPv6 rule has refused, or None without that rule."""
        found = re.search(r"meta nfproto ipv6 counter packets (\d+) .*reject", rules())
        return int(found.group(1)) if found else None

    def check(name, expected, good, output):
        log(f"{'ok    ' if good else 'FAILED'} {name}. Expected: {expected}. Got: {' / '.join(output.split(chr(10)))}")
        if not good:
            failed.append(name[0])
            failing(failed)

    # curl's exit 7 is a connection that was refused at once. 28 is a timeout: the request left the VM.
    with Listener() as mac:
        url = f"http://192.168.5.2:{mac.port}/"  # Lima's gateway, which forwards to this Mac's localhost.
        output = get(url)
        check("A: the admin account to the Mac", "200", output == "200" and mac.hits == 1, output)
        output, hits = get(url, *job), mac.hits
        check("B: a job to the Mac", "curl: (7), and no request here", "curl: (7)" in output and hits <= 1, output)
    output = get("http://10.255.255.1/", *job)
    check("C: a job to a private address", "curl: (7)", "curl: (7)" in output, output)
    output = get("https://github.com/", *job)
    check("D: a job to the internet", "200", output == "200", output)
    output = run(*job, "sudo", "-n", "true")
    check("E: a job becomes root", "a password is required", "a password is required" in output, output)
    output = run(*job, "/usr/sbin/nft", "flush", "ruleset")
    check("F: a job removes the firewall", "Operation not permitted", "Operation not permitted" in output, output)
    rejects = sum("reject" in line for line in rules().split("\n"))
    check("G: the reject rules, for IPv4 and IPv6", "2", rejects == 2, str(rejects))
    # The VM has no IPv6 route out, and then curl says 7 as well. So add a route and a neighbor that
    # doesn't exist: what isn't refused leaves the VM and gets no answer. The neighbor is permanent, or
    # the kernel would look for it, and the rule refuses the kernel's own packets too.
    output = run("sudo", "ip", "-6", "route", "replace", "2001:db8::/32", "dev", "eth0")
    output += run("sudo", "ip", "-6", "neigh", "replace", "2001:db8::1", "lladdr", "02:00:00:00:00:01", "dev", "eth0", "nud", "permanent")
    url = "http://[2001:db8::1]/"
    admin, before, output, after = get(url), refused(), output + get(url, *job), refused()
    check(
        "H: a job over IPv6", "curl: (28) for the admin account, curl: (7) for the job, and more refused packets",
        "curl: (28)" in admin and "curl: (7)" in output and None not in (before, after) and after > before,
        f"{admin}\n{output}\npackets {before} to {after}",
    )
    return failed


class Lima:
    """The pool's VMs: `<prefix>-base-<commit>` is stopped and never runs a job; the rest are clones."""

    def __init__(self, repo, login):
        self.repo, self.login = repo, login
        self.prefix = "ci-" + repo.rsplit("/", 1)[1]
        self.state = Path.home() / ".cache" / f"{self.prefix}-vm"
        self.numbers = count(1)  # Two threads may each boot a VM.
        self.reason = None  # See `unsafe`.

    def ctl(self, *args, **options):
        options = {"capture_output": True, "timeout": 300, **options}
        return subprocess.run(["limactl", *args], check=True, text=True, **options)

    def names(self):
        names = self.ctl("list", "--format", "{{.Name}}").stdout.split()
        return [name for name in names if re.fullmatch(rf"{self.prefix}-(base-[0-9a-f]{{12}}(-2)?|job-[0-9]+-[0-9]+)", name)]

    def base(self):
        """The finished base, or None. The file is written last, so a half-built one is never used."""
        try:
            name = (self.state / "base").read_text().strip()
        except FileNotFoundError:
            return None
        return name if name in self.names() else None

    def commit(self):
        return (self.base() or "").removeprefix(f"{self.prefix}-base-")[:12]

    def shell(self, name, *command, slot=False, **options):
        prefix = [sys.executable, str(COMPILE_SLOT)] if slot and COMPILE_SLOT.exists() else []
        return subprocess.run(
            [*prefix, "limactl", "shell", "--workdir", "/", name, *command], check=True, text=True, **options
        )

    def script(self, name, file, *args, user="root", **options):
        """Run one of ci/vm's scripts in the VM. Read whole first, so its commands can't eat it."""
        read = 'script=$(cat) && exec bash -c "$script" "$0" "$@"'
        text = (ROOT / "ci/vm" / file).read_text()
        self.shell(name, "sudo", "-u", user, "-H", "bash", "-c", read, file, *args, input=text, timeout=BUILD_SECONDS, **options)

    def build(self, commit, fresh):
        """A base at this commit: from the Ubuntu image, or from the last base. That one stays in use
        until the new one has passed the firewall checks."""
        old, new = self.base(), f"{self.prefix}-base-{commit[:12]}"
        if new == old:
            new += "-2"
        if new in self.names():
            self.ctl("delete", "-f", new)
        try:
            if fresh or not old:
                template = str(ROOT / "ci/vm/lima.yaml")
                self.ctl("start", "--tty=false", "--timeout=3m", "--name", new, template, capture_output=False, timeout=BUILD_SECONDS)
                self.script(new, "provision.sh", self.repo, self.login)
            else:
                self.ctl("clone", "--tty=false", old, new)
                self.ctl("start", "--tty=false", new)
            self.script(new, "warm.sh", self.repo, commit, user="runner", slot=True)
            self.ctl("stop", new)
            self.check(new)
            self.state.mkdir(parents=True, exist_ok=True)
            (self.state / "base.new").write_text(new + "\n")
            (self.state / "base.new").replace(self.state / "base")
        except BaseException:  # Ctrl-C too.
            self.delete(new)
            raise
        self.passed()  # Not before the switch: the mark may be about the last base.
        if old:
            self.delete(old)

    def unsafe(self):
        """Why no job may run here, or None. A file keeps it, so `serve` can't just be started again.
        It counts when it is empty too, as a full disk leaves it."""
        try:
            return self.reason or (self.state / "unsafe").read_text().strip() or "an image failed a firewall check"
        except FileNotFoundError:
            return None

    def passed(self):
        (self.state / "unsafe").unlink(missing_ok=True)
        self.reason = None

    def check(self, base):
        """Raise Unsafe unless a clone of this base passes every firewall check."""
        def mark(failed):  # At once: the rest may hang or be cut off.
            error = Unsafe(base, failed)
            if not error.offline:
                self.reason = str(error)
                (self.state / "unsafe").write_text(self.reason + "\n")

        log(f"testing the firewall of {base}")
        name = self.boot(base)
        try:
            failed = firewall(lambda *command: self.answer(name, *command), mark)
        finally:
            self.delete(name)
        if failed:
            raise Unsafe(base, failed)
        if base == self.base():
            self.passed()

    def answer(self, name, *command):
        """What a command in the VM prints, errors included, whether it works or not. In its own session:
        Ctrl-C on `serve` would end it too, and that would look like a failed check."""
        done = subprocess.run(
            ["limactl", "shell", "--workdir", "/", name, *command],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=60,
            start_new_session=True,
        )
        return done.stdout.strip()

    def boot(self, base=None):
        name = f"{self.prefix}-job-{os.getpid()}-{next(self.numbers)}"
        try:
            self.ctl("clone", "--tty=false", base or self.base(), name)
            self.ctl("start", "--tty=false", name)
        except BaseException:
            self.delete(name)
            raise
        return name

    def start_jobs(self, name, configs):
        lines = "".join(f"{job} {config}\n" for job, config in configs.items())
        self.shell(
            name, "sudo", "-u", "runner", "-H", "/usr/local/lib/ci-vm/start-jobs",
            input=lines, capture_output=True, timeout=60,
        )

    def delete(self, name):
        try:
            subprocess.run(["limactl", "delete", "-f", name], capture_output=True, timeout=60)
        except subprocess.TimeoutExpired:
            log(f"{name} not deleted: limactl hangs")

    def clear(self, base=False):
        """Delete what a cut-off `serve` or `bake` left; with `base`, the finished base too."""
        keep = None if base else self.base()
        for name in self.names():
            if name != keep:
                self.delete(name)


class Served:
    def __init__(self, attempt, vm, since):
        self.attempt, self.vm, self.since = attempt, vm, since
        self.jobs = set()  # Those that got a runner.
        self.failures = 0


class Moving:
    """A run on its way to GitHub's machines: cancelled first, then run again."""

    def __init__(self, attempt):
        self.attempt = attempt
        self.asked = None  # When it was last told to cancel.
        self.reruns = 0  # Requests to run it again.
        self.next = float("-inf")  # When the next of those may go.


class Pool:
    """One step of `serve`, apart from the clock and the threads, so a test can drive it."""

    def __init__(self, github, lima, login, background):
        self.github, self.lima, self.login = github, lima, login
        self.background = background  # Runs a function now (tests) or on a thread.
        self.spare = None
        self.booting = False
        self.busy = {}  # run id -> Served
        self.tries = {}  # (run id, attempt) -> VMs it was given
        self.waited = set()  # Run ids that waited at the last step. GitHub lists only the newest runs.
        self.moving = {}  # run id -> Moving
        self.moved = set()  # (run id, attempt) that a move created.
        self.left = {}  # run id -> attempt, cancelled but not run again
        self.changed = float("-inf")  # When the last move ended.
        self.unborn = set()  # Run ids without a job yet, such as one that waits for an older run to end.
        self.took = deque([GITHUB_SECONDS], maxlen=5)  # Seconds the last runs took here. A guess to start.
        self.on = False  # Does ci.yml send new runs here? None: a write failed, or only its answer did.
        self.held = False  # `vm.py off` ran somewhere: never on again in this process.
        self.paused = float("-inf")  # When new runs, or a moved one, last went to GitHub's machines.
        self.empty = None  # Since when there is no spare.
        self.refreshed = float("-inf")
        self.building = False
        self.stale = False  # The base moved, so the spare is a clone of the old one.

    def refill(self):
        """Keep one VM booted, also while MAX_RUNS others work: the next run starts in it at once."""
        if self.spare or self.booting:
            return
        self.booting = True

        def boot():
            try:
                self.spare = self.lima.boot()
            except Exception as error:  # The next step tries again.
                log(f"a VM didn't boot: {error}")
            finally:
                self.booting = False

        self.background(boot)

    def refresh(self, now):
        """Catch up with main in a clone of the base, while the old one still serves."""
        if self.building or self.busy or now - self.refreshed < REFRESH_SECONDS:
            return
        self.refreshed = now
        main = self.github.main()
        if main[:12] == self.lima.commit():
            return
        self.building = True

        def build():
            try:
                self.lima.build(main, fresh=False)
                self.stale = True
                log(f"the base is at main's {main[:12]}")
            except Exception as error:  # The old base still works.
                log(f"the base didn't move to {main[:12]}: {error}")
            finally:
                self.building = False

        self.background(build)

    def release(self, run_id):
        self.lima.delete(self.busy.pop(run_id).vm)
        self.github.forget(run_id)

    def supply(self, run):
        """A runner for each job that waits for one."""
        served = self.busy[run["id"]]
        listed = self.github.jobs(run)
        jobs = [job for job in waiting(run, listed) if job not in served.jobs]
        if not jobs:
            return
        if not set(jobs) <= set(JOBS):  # It can't end here.
            self.release(run["id"])
            self.move(run["id"], served.attempt, f"no runner for {', '.join(set(jobs) - set(JOBS))}")
            return
        if served.failures < TRIES:
            served.jobs.update(jobs)
            try:
                with ThreadPoolExecutor(len(jobs)) as pool:
                    configs = list(pool.map(lambda job: self.github.runner(run, job), jobs))
                self.lima.start_jobs(served.vm, dict(zip(jobs, configs)))
                return
            except Exception as error:
                log(f"run {run['id']}: {', '.join(jobs)}: {error}")
                served.jobs.difference_update(jobs)
                served.failures += 1
                if served.jobs:  # Others got a runner in this VM: try these again.
                    self.github.forget(run["id"], jobs)
                    if served.failures < TRIES:
                        return
        # Another VM may do better, but this one stays until the jobs it runs have ended.
        ours = {label(run, job) for job in served.jobs}
        if any(job["status"] != "completed" and ours.intersection(job["labels"]) for job in listed):
            return
        self.release(run["id"])
        if self.tries[run["id"], served.attempt] >= TRIES:
            self.move(run["id"], served.attempt, f"no runner in {TRIES} VMs")

    def runs(self):
        """GitHub's newest runs, and those that are ours but no longer among them."""
        runs = {run["id"]: run for run in self.github.runs()}
        for run_id in (self.waited | self.busy.keys()) - runs.keys():
            runs[run_id] = self.github.run(run_id)
        for run_id in self.left.keys() & runs.keys():
            if runs[run_id]["run_attempt"] != self.left[run_id]:  # Someone ran it again.
                del self.left[run_id]
        return runs

    def queue(self, runs):
        """The runs that wait for a VM, the longest wait first. GitHub lists the newest first."""
        active = [
            run for run_id, run in runs.items()
            if run["status"] != "completed" and run_id not in self.busy and run_id not in self.moving
            and trusted(run, self.github.repo, self.login)
        ]
        with ThreadPoolExecutor(8) as pool:
            listed = list(pool.map(self.github.jobs, active))
        self.unborn = {run["id"] for run, jobs in zip(active, listed) if not jobs}
        queue = [run for run, jobs in zip(active, listed) if waiting(run, jobs)]
        return sorted(queue, key=lambda run: (run["run_started_at"], run["id"]))

    def waits(self, now, queued):
        """How long each of `queued` runs is likely to wait for a VM, and then the next new run."""
        usual = median(self.took)
        boot = 0 if self.spare or self.empty is None else now - self.empty
        # What takes longer than usual, a run or a boot, is expected to take as long again.
        free = [max(boot, abs(usual - (now - served.since))) for served in self.busy.values()]
        free += [boot] * (MAX_RUNS - len(free))
        heapq.heapify(free)
        waits = []
        for _ in range(queued + 1):
            waits.append(free[0])
            heapq.heapreplace(free, free[0] + usual)
        return waits

    def open(self):
        self.write(self.login)

    def write(self, value):
        self.on = None
        self.github.switch(value)
        self.on = value == self.login

    def look(self):
        """After a write that failed, read what the variable is: the write may have worked."""
        if self.on is None:
            self.on = self.github.switched() == self.login

    def pause(self, now):
        """New runs use GitHub's machines. Raises if ci.yml may still send them here."""
        self.look()
        if not self.on:
            return
        self.paused = now
        if self.github.switched() == self.login:
            self.write(PAUSED)
            log("paused: new runs use GitHub's machines")
        else:
            self.on = False
            self.hold()

    def resume(self):
        if self.github.switched() == PAUSED:
            self.open()
            log(f"on: pull requests by {self.login} run here. Ctrl-C turns it off")
        else:
            self.hold()

    def hold(self):
        self.held = True
        log(f"{VARIABLE} was changed elsewhere, so the pool stays off. Start `serve` again to turn it on")

    def route(self, now, queue):
        """Send runs where they end first: new ones by the variable, waiting ones by a move."""
        self.look()
        waits = self.waits(now, len(queue))
        if waits[-1] > GITHUB_SECONDS:
            self.pause(now)
        for run, wait in zip(queue, waits):
            # One that comes back from a move still asking for a VM is served in its turn instead.
            if wait > GITHUB_SECONDS and (run["id"], run["run_attempt"]) not in self.moved:
                self.move(run["id"], run["run_attempt"], f"about {wait:.0f} s to wait for a VM")
        room = self.spare and len(self.busy) < MAX_RUNS and not queue and not self.moving
        if room and not self.on and not self.held and now - self.paused >= GITHUB_SECONDS:
            self.resume()

    def move(self, run_id, attempt, reason):
        log(f"run {run_id}: {reason}. Moving it to GitHub's machines")
        self.moving[run_id] = Moving(attempt)

    def carry(self, now):
        """The next step of each move. The run must end before GitHub takes the request to run it again."""
        if self.moving:
            self.pause(now)  # Or the new attempt would ask for a VM again.
        for run_id, moving in list(self.moving.items()):
            try:
                if self.carried(run_id, moving, now):
                    del self.moving[run_id]
                    self.changed = now
            except Exception as error:
                log(f"run {run_id}: {error}")

    def superseded(self, run):
        """Has the run's branch moved on, or is it gone? Run again, the run would cancel the newer
        commit's: they share a concurrency group."""
        return self.github.head(run["head_branch"]) != run["head_sha"]

    def carried(self, run_id, moving, now):
        run = self.github.run(run_id)
        if run["run_attempt"] != moving.attempt:  # Someone ran it again.
            return True
        if run["status"] != "completed":
            if moving.asked is None or now - moving.asked >= CANCEL_SECONDS:
                # `ci` has `if: always()`, so after a plain cancel it waits for its runner for ever.
                force, moving.asked = moving.asked is not None, now
                self.github.cancel(run_id, force)
            return False
        if moving.asked is None or run["conclusion"] == "success":  # It ended by itself.
            return True
        if now < moving.next:
            return False
        if self.superseded(run):
            log(f"run {run_id}: cancelled. {run['head_branch']} has moved on or is gone")
            return True
        if (run_id, moving.attempt) in self.moved or moving.reruns >= RERUNS:
            log(f"run {run_id}: cancelled, but not moved. Run `gh run rerun {run_id}`")
            self.left[run_id] = moving.attempt
            return True
        moving.next = now + CANCEL_SECONDS * 2**moving.reruns
        moving.reruns += 1
        self.github.rerun(run_id)
        self.moved.add((run_id, moving.attempt + 1))
        self.paused = now
        log(f"run {run_id}: runs again on GitHub's machines")
        return True

    def step(self, now=0.0):
        if self.stale and self.spare:
            self.lima.delete(self.spare)
            self.spare, self.stale = None, False
        if self.spare:
            self.empty = None
        elif self.empty is None:
            self.empty = now
        runs = self.runs()
        for run_id, served in list(self.busy.items()):
            run = runs[run_id]
            if run["status"] == "completed" or run["run_attempt"] != served.attempt:
                log(f"run {run_id}: {run['conclusion'] or 'run again'}")
                if run["conclusion"] in ("success", "failure"):
                    self.took.append(now - served.since)
                self.release(run_id)
            elif now - served.since > RUN_SECONDS:
                self.release(run_id)
                self.move(run_id, served.attempt, f"no end after {RUN_SECONDS} s")
            else:
                self.supply(run)
        queue = self.queue(runs)
        self.waited = {run["id"] for run in queue}
        while queue and self.spare and len(self.busy) < MAX_RUNS:
            run = queue.pop(0)
            attempt = run["id"], run["run_attempt"]
            self.tries[attempt] = self.tries.get(attempt, 0) + 1
            self.busy[run["id"]] = Served(run["run_attempt"], self.spare, now)
            log(f"run {run['id']} ({run['head_branch']}): {self.spare}")
            self.spare = None
            self.supply(run)
        self.refill()
        self.route(now, queue)
        self.carry(now)
        self.refresh(now)

    def turn_off(self):
        try:
            self.github.switch(None)
        except Exception as error:
            log(f"not off yet: {error}")
            return False
        self.on = False
        log("off: new runs use GitHub's machines")
        return True

    def close(self, clock=time.monotonic, sleep=time.sleep):
        """`serve` ends: turn the pool off, and move every run that has a VM or waits for one. False
        if something is left, which it names."""
        off = self.turn_off()
        for run_id, served in list(self.busy.items()):
            self.release(run_id)
            self.move(run_id, served.attempt, "cut off")
        start = self.changed = clock()
        while True:
            now, looked = clock(), False
            off = off or self.turn_off()
            try:
                if off:  # Until then, a run that runs again would ask for a VM again.
                    for run in self.queue(self.runs()):
                        self.move(run["id"], run["run_attempt"], "no VM any more")
                    looked = True
                    self.carry(now)
            except Exception as error:
                log(f"{error}")
            # A run created just before may not have its jobs yet, and they may ask for a VM.
            if looked and not self.moving and not self.unborn and now - self.changed >= SETTLE_SECONDS:
                break
            if now - start >= CLOSE_SECONDS:
                break
            sleep(POLL_SECONDS)
        if not off:
            log("NOT off: new runs wait for a VM. Run `scripts/ci/vm.py off`")
        attempts = self.left | {run_id: moving.attempt for run_id, moving in self.moving.items()}
        for run_id, attempt in attempts.items():
            cancel, rerun, unsure = run_id in self.moving, True, ""
            try:
                run = self.github.run(run_id)
                if run["run_attempt"] != attempt:  # Someone ran it again, or deleted it.
                    cancel = rerun = False
                else:
                    cancel, rerun = run["status"] != "completed", not self.superseded(run)
            except Exception:
                unsure = ", unless its branch has a newer commit"
            if cancel or rerun:
                steps = [f"`gh run cancel --force {run_id}`"] * cancel + [f"`gh run rerun {run_id}`{unsure}"] * rerun
                log(f"run {run_id} is not moved. Run {', then '.join(steps)}")
            else:  # It is settled: a newer run or attempt counts.
                self.moving.pop(run_id, None)
                self.left.pop(run_id, None)
        for run_id in self.unborn:
            log(f"run {run_id} has no jobs yet. If they wait for a VM, move it as docs/ci.md says")
        if not looked:
            log("GitHub didn't answer, so more runs may wait for a VM: see docs/ci.md")
        return looked and not (self.moving or self.left or self.unborn)


def on_a_thread(work):
    threading.Thread(target=work, daemon=True).start()


def serve(github, lima, login, clock=time.monotonic, sleep=time.sleep):
    if not lima.base():
        sys.exit("vm.py: no base VM yet: run `scripts/ci/vm.py bake`")
    stop = threading.Event()
    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, lambda *_: stop.set())
    pool = Pool(github, lima, login, on_a_thread)
    try:
        # A killed `serve` may have left the pool on. The steps turn it on once a VM has booted, and
        # move the runs that wait if none does.
        pool.write(PAUSED)
        lima.clear()
        github.forget()
        if not lima.unsafe():
            log("booting a VM")
            pool.refill()
        last = time.time()
        while not (stop.wait(POLL_SECONDS) or lima.unsafe()):  # Catching up with main runs the checks.
            if time.time() - last > 60:  # The Mac slept, and the booted VM's clock may be behind.
                pool.stale = True
            last = time.time()
            try:
                pool.step(clock())
            except Exception as error:  # The network goes away when the Mac sleeps.
                log(f"{error}")
    finally:
        try:
            closed = pool.close(clock, sleep)
            while pool.booting or pool.building:
                time.sleep(0.5)
        finally:
            lima.clear()
    if lima.unsafe():
        sys.exit(f"vm.py: {lima.unsafe()}. A job may reach this Mac, so none runs here now. {RESUME}")
    if not closed:
        sys.exit(1)


def alone(lima):
    """One vm.py at a time changes the pool's VMs; the lock goes with the process."""
    lima.state.mkdir(parents=True, exist_ok=True)
    lock = open(lima.state / "lock", "a")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        sys.exit("vm.py: another vm.py is at work on this pool")
    return lock


def bake(github, lima):
    lima.clear()  # A killed `bake` leaves an image, and maybe a VM that runs.
    free = shutil.disk_usage(Path.home()).free / 1e9
    if free < BAKE_GB:
        sys.exit(f"vm.py: {free:.1f} GB of disk space is free, and a bake needs {BAKE_GB} GB")
    try:
        lima.build(github.main(), fresh=True)
    except Unsafe as error:
        kept = f"vm.py: {error}, so it is deleted. Still the current one: {lima.base() or 'none'}"
        sys.exit(kept if error.offline else f"{kept}. `serve` doesn't start now. {RESUME}")


def bench(lima, runs=3):
    core = next((ROOT / "crates").glob("*-core")).relative_to(ROOT)
    for _ in range(runs):
        start = time.monotonic()
        name = lima.boot()
        try:
            log(f"boot {time.monotonic() - start:.1f} s")
            lima.script(name, "bench.sh", lima.repo, str(core), user="runner", slot=True)
        finally:
            lima.delete(name)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["bake", "check", "serve", "off", "status", "bench", "delete"])
    command = parser.parse_args().command
    repo = (ROOT / ".github/home-repository").read_text().strip()
    login = subprocess.run(
        ["gh", "api", "user", "--jq", ".login"], check=True, capture_output=True, text=True
    ).stdout.strip()
    github, lima = GitHub(repo, login), Lima(repo, login)
    lock = alone(lima) if command in ("bake", "check", "serve", "bench", "delete") else None
    if command == "bake":
        bake(github, lima)
    elif command == "check":
        try:
            lima.check(lima.base() or sys.exit("vm.py: no base VM yet: run `scripts/ci/vm.py bake`"))
        except Unsafe as error:
            sys.exit(f"vm.py: {error}. " + ("Is the network down?" if error.offline else f"`serve` doesn't start now. {RESUME}"))
    elif command == "serve":
        serve(github, lima, login)
    elif command == "off":
        github.switch(None)
    elif command == "bench":
        bench(lima)
    elif command == "delete":
        github.switch(None)
        lima.clear(base=True)
    else:
        print(f"pool: {github.switched() or 'off'}\nbase: {lima.base() or 'none'}")
        print("\n".join(lima.names()))
        if lima.unsafe():
            print(f"{lima.unsafe()}. `serve` doesn't start. {RESUME}")
    del lock


if __name__ == "__main__":
    main()
