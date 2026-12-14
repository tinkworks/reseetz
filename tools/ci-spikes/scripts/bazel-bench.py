#!/usr/bin/env python3
"""Time, CPU, memory and disk of CI's checks under Cargo and under Bazel (docs/benchmarks.md, Z rows).

    sudo -E env "PATH=$PATH" tools/ci-spikes/scripts/bazel-bench.py [--rounds 3] [--out raw.json] [op...]

Linux only, as root, from a throwaway clean checkout: every command runs as the calling user in a
cgroup of its own, which counts all its processes, Bazel's background server included.

Operations: `lint` (clippy, warnings as errors), `test` (the tests both tools run), `both`
(lint and test in one Bazel command; Cargo runs them as two jobs), `release` (the `reseetz` binary).
States each one starts from:
  clean  nothing built; dependencies and toolchains downloaded
  pr     a new machine with what CI keeps from main. Cargo: built dependencies, no workspace
         crates (rust-cache). Bazel: no server, an empty output base, main's results in a cache
  warm   the machine that just built main. Cargo: its target directory. Bazel: its running server
Changes: none, a function body in the `reseetz` app, or one in `reseetz-core`, with a new random literal, so
no cache has seen it. Cargo and Bazel alternate within a round.

Per run: wall seconds; CPU seconds (user and system); peak MB of process memory (anonymous and
shared, sampled every 20 ms; no page cache); MB written to disk; MB the build state grew by.
"""

import argparse
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path

EDITS = {
    "none": None,
    "app": ("apps/reseetz/src/cmd/env.rs", "let mut s = String::new();"),
    "core": ("crates/reseetz-core/src/stats.rs", "let s = s.trim();"),
}
SKIP = "not (binary(e2e) & test(/license_is_one_choice_|publish_|release_|set_version_/))"
CARGO = {
    "lint": ["clippy", "--locked", "--all-targets", "--profile", "ci", "--", "-D", "warnings"],
    "test": ["nextest", "run", "--locked", "--cargo-profile", "ci", "--profile", "ci", "-E", SKIP],
    "release": ["build", "--locked", "--release", "-p", "rb"],
}
BAZEL = {
    "lint": ["build", "--config=clippy", "--output_groups=clippy_checks", "//..."],
    "test": ["test", "//..."],
    "both": ["test", "--config=clippy", "//..."],
    "release": ["build", "-c", "opt", "//apps/reseetz:reseetz"],
}
CGROUPS = Path("/sys/fs/cgroup/bazel-bench")
UID, GID = int(os.environ["SUDO_UID"]), int(os.environ["SUDO_GID"])
MB = 1_000_000


def stat(path: Path, *keys: str) -> int:
    pairs = (line.split()[:2] for line in path.read_text().splitlines())
    return sum(int(v) for k, v in pairs if k in keys)


class Group:
    """A cgroup: what runs in it is counted, background servers included."""

    def __init__(self, name: str) -> None:
        self.path = CGROUPS / name
        self.path.mkdir()

    def run(self, args: list[str], target: Path | None = None) -> None:
        def enter() -> None:
            (self.path / "cgroup.procs").write_text(str(os.getpid()))
            os.setgid(GID)
            os.setuid(UID)

        env = os.environ | {"CARGO_INCREMENTAL": "0", "CARGO_TERM_COLOR": "never"}
        if target:
            env["CARGO_TARGET_DIR"] = str(target)
        with tempfile.TemporaryFile("w+") as log:
            code = subprocess.Popen(args, env=env, stdout=log, stderr=log, preexec_fn=enter).wait()  # noqa: PLW1509
            if code:
                log.seek(0)
                raise SystemExit(f"{' '.join(args)} failed ({code}):\n{log.read()[-3000:]}")

    def written(self) -> int:
        os.sync()
        return sum(int(v) for v in re.findall(r"wbytes=(\d+)", (self.path / "io.stat").read_text()))

    def measure(self, args: list[str], state: Path, target: Path | None = None) -> dict[str, float]:
        peak, done = 0, threading.Event()

        def sample() -> None:
            nonlocal peak
            while not done.wait(0.02):
                peak = max(peak, stat(self.path / "memory.stat", "anon", "shmem"))

        size, wrote, cpu = disk(state), self.written(), stat(self.path / "cpu.stat", "usage_usec")
        sampler = threading.Thread(target=sample)
        sampler.start()
        start = time.perf_counter()
        try:
            self.run(args, target)
            wall = time.perf_counter() - start
        finally:
            done.set()
            sampler.join()
        return {
            "wall": wall,
            "cpu": (stat(self.path / "cpu.stat", "usage_usec") - cpu) / 1e6,
            "memory": peak / MB,
            "written": (self.written() - wrote) / MB,
            "disk": (disk(state) - size) / MB,
        }

    def close(self) -> None:
        for _ in range(100):
            if not (self.path / "cgroup.procs").read_text():
                self.path.rmdir()
                return
            time.sleep(0.1)
        raise SystemExit(f"{self.path}: something still runs")


def clear() -> None:
    """Stops whatever a failed command left running, a Bazel server say, and removes its group."""
    for group in (p for p in CGROUPS.iterdir() if p.is_dir()):
        (group / "cgroup.kill").write_text("1")
        while (group / "cgroup.procs").read_text():
            time.sleep(0.1)
        group.rmdir()


def disk(path: Path) -> int:
    if not path.exists():
        return 0
    return int(subprocess.run(["du", "-s", "-B1", str(path)], check=True, capture_output=True, text=True).stdout.split()[0])


def edit(where: str) -> None:
    if EDITS[where] is None:
        return
    path, anchor = EDITS[where]
    n = f"1_{random.randrange(1000):03}_{random.randrange(1000):03}_{random.randrange(1000):03}"
    text = Path(path).read_text()
    new = re.sub(rf"(?m)^( *)({re.escape(anchor)})$", rf"\1\2\n\1std::hint::black_box({n}_u64);", text, count=1)
    if new == text:
        raise SystemExit(f"{path}: no {anchor!r}")
    Path(path).write_text(new)


def restore() -> None:
    for change in filter(None, EDITS.values()):
        subprocess.run(["git", "-c", "safe.directory=*", "checkout", "-q", "--", change[0]], check=True)


class Bench:
    def __init__(self, work: Path, rounds: int) -> None:
        self.work, self.rounds = work, rounds
        self.results: dict[str, list[dict[str, float]]] = {}
        self.count = 0
        meta = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version=1"], check=True, capture_output=True)
        self.crates = [a for p in json.loads(meta.stdout)["packages"] for a in ("-p", p["name"])]

    def group(self) -> Group:
        self.count += 1
        return Group(str(self.count))

    def record(self, op: str, state: str, where: str, tool: str, got: dict[str, float]) -> None:
        self.results.setdefault(f"{op} {state} {where} {tool}", []).append(got)
        print(f"  {op} {state} {where} {tool}: " + " ".join(f"{k}={v:.1f}" for k, v in got.items()), flush=True)

    def cargo(self, op: str, target: Path, measured: bool = True) -> dict[str, float] | None:
        group, args = self.group(), ["cargo", *CARGO[op]]
        got = group.measure(args, target, target) if measured else group.run(args, target)
        group.close()
        return got

    def bazel_args(self, op: str, base: Path, cache: str) -> list[str]:
        flags = {"none": [], "read": ["--remote_upload_local_results=false"], "write": []}[cache]
        if cache != "none":
            flags = [*flags, f"--disk_cache={self.work / 'shared'}"]
        command, *rest = BAZEL[op]
        return ["bazel", f"--output_base={base}", command, *flags, *rest]

    def bazel_new(self, op: str, cache: str) -> dict[str, float]:
        """One command on a machine with no server and no output base, which is then deleted."""
        base, group = self.work / "new", self.group()
        got = group.measure(self.bazel_args(op, base, cache), base)
        group.run(["bazel", f"--output_base={base}", "shutdown"])
        group.close()
        shutil.rmtree(base)
        return got

    def op(self, op: str) -> None:
        target = {state: self.work / f"cargo-{op}-{state}" for state in ("clean", "pr", "warm")}
        cargo = op in CARGO
        for _ in range(self.rounds):
            if cargo:
                self.record(op, "clean", "none", "cargo", self.cargo(op, target["clean"]))
                shutil.rmtree(target["clean"])
            self.record(op, "clean", "none", "bazel", self.bazel_new(op, "none"))
        self.bazel_new(op, "write")
        base, server = self.work / f"bazel-{op}-warm", self.group()
        server.run(self.bazel_args(op, base, "none"))
        if cargo:
            self.cargo(op, target["pr"], measured=False)
            self.cargo(op, target["warm"], measured=False)
        profile = "release" if op == "release" else "ci"
        for _ in range(self.rounds):
            for where in EDITS:
                edit(where)
                if cargo:
                    clean = self.group()
                    clean.run(["cargo", "clean", "--profile", profile, *self.crates], target["pr"])
                    clean.close()
                    self.record(op, "pr", where, "cargo", self.cargo(op, target["pr"]))
                self.record(op, "pr", where, "bazel", self.bazel_new(op, "read"))
                if cargo:
                    self.record(op, "warm", where, "cargo", self.cargo(op, target["warm"]))
                self.record(op, "warm", where, "bazel", server.measure(self.bazel_args(op, base, "none"), base))
                restore()
                if where != "none":  # back to what building main leaves
                    if cargo:
                        self.cargo(op, target["warm"], measured=False)
                    server.run(self.bazel_args(op, base, "none"))
        server.run(["bazel", f"--output_base={base}", "shutdown"])
        server.close()
        print(f"sizes {op}: " + ", ".join(
            f"{name} {disk(path) / MB:.0f} MB" for name, path in {
                "cargo target": target["warm"], "cargo target, dependencies only": target["pr"],
                "bazel output base": base, "of it downloads (external)": base / "external",
                "bazel shared cache": self.work / "shared",
            }.items()), flush=True)  # fmt: skip
        for path in (*target.values(), base, self.work / "shared"):
            shutil.rmtree(path, ignore_errors=True)


def main() -> None:
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("--rounds", type=int, default=3)
    args.add_argument("--out", type=Path)
    args.add_argument("op", nargs="*", default=list(BAZEL))
    opts = args.parse_args()
    # reseetz-web's build script reruns every time while web/dist is missing.
    Path("web/dist").mkdir(parents=True, exist_ok=True)
    for parent in (CGROUPS.parent, CGROUPS):
        parent.mkdir(exist_ok=True)
        (parent / "cgroup.subtree_control").write_text("+cpu +memory +io")
    clear()  # a run that was killed leaves its groups and servers
    work = Path(tempfile.mkdtemp(prefix="bazel-bench.", dir="/var/tmp"))
    os.chown(work, UID, GID)
    bench = Bench(work, opts.rounds)
    try:
        for op in opts.op:
            bench.op(op)
    finally:
        restore()
        clear()
        if opts.out:
            opts.out.write_text(json.dumps(bench.results, indent=1) + "\n")
        shutil.rmtree(work, ignore_errors=True)
    for name, runs in bench.results.items():
        cells = []
        for key in runs[0]:
            t = [r[key] for r in runs]
            cells.append(f"{key} {statistics.median(t):.2f} ({min(t):.2f}-{max(t):.2f})")
        print(f"{name:26} n={len(runs)}  " + "  ".join(cells))


if __name__ == "__main__":
    main()
