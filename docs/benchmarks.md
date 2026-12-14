# Benchmarks

This file is the one source of every number reseetz publishes. Each row gives our value, the
date, the machine and the command that reproduces it. The README and other docs only quote rows
from here, by row id. The rules are in [AGENTS.md](../AGENTS.md#benchmarks-and-public-docs).

Values are medians. A row shows how many runs it took and their range. A number from a shared or
CI machine says so in its machine column.

## Machines

| Id | Machine |
| --- | --- |
| `cloud-4` | Claude Code cloud VM: 4 vCPU Intel Xeon @ 2.10 GHz, 15 GiB RAM, Linux 6.18, rustc 1.99.1. A shared host, not a quiet one: load average was 1.7–4.9 during these runs, and server and load generator share its 4 cores. |
| `gha` | GitHub-hosted `ubuntu-latest` runners (shared machines), as `.github/workflows/ci.yml` uses them: warm `rust-cache`, `ci` profile. |
| `cloud-4b` | Claude Code cloud VM: 4 vCPU Intel Xeon @ 2.30 GHz, 15 GiB RAM, Linux 6.18, rustc 1.99.1 (default linker: rust-lld). A shared host, not a quiet one: load average 0.5–4.0 during these runs. GitHub API calls from it go through an HTTPS proxy. |
| `m3max-busy` | Apple M3 Max (16 CPUs), 128 GiB RAM, macOS 26.6.2, rustc 1.99.1. A busy machine, not a quiet one: self-hosted CI runners were building on it, so compare the variants in a row with each other, not with other machines. |
| `vm-4` | Lima VM limited to 4 vCPU and 16 GiB RAM on an Apple M3 Max laptop: Ubuntu 24.04 arm64, rustc 1.99.1, lld. Shaped like a GitHub-hosted runner, but with faster cores of another architecture: the same CI-warm `test` command takes 5.10 s here (U10) and about 8.5 s on `gha` (compile plus tests, C5). Three VMs ran at once, and unrelated CI jobs shared the host. |
| `vm-8` | A VM of the pull request pool (`ci/vm/lima.yaml`): 8 vCPU and 12 GiB RAM on an Apple M3 Max laptop, Ubuntu 24.04 arm64, rustc 1.99.1. Other builds shared the host: its load average was 24–25 or more on 16 CPUs. |

## Build loop

What you wait for between saving a file and seeing the result.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| B1 | `cargo c` from an empty `target/` (dependencies already downloaded) | 19.5 s | 3 (18.9–19.9 s) | 2026-12-10 | `cloud-4` | `hyperfine --runs 3 --prepare 'cargo clean -q' 'cargo c -q'` |
| B2 | `cargo c` after a one-line edit in `reseetz-core` | 0.81 s | 5 (0.79–0.83 s) | 2026-12-10 | `cloud-4` | `hyperfine --runs 5 --warmup 1 --prepare 'echo "// bench $RANDOM" >> crates/reseetz-core/src/lib.rs' --conclude 'git checkout -q -- crates/reseetz-core/src/lib.rs' 'cargo c -q'` |
| B3 | `cargo t` (every test, nextest) after a one-line edit in `reseetz-core` | 2.73 s | 5 (2.45–2.83 s) | 2026-12-10 | `cloud-4` | as B2, timing `'cargo t --no-fail-fast'` |
| B4 | CI wall time, push to `main` (jobs run in parallel) | 52 s | 3 (44–99 s) | 2026-12-10 | `gha` | `gh api "repos/tinkworks/reseetz/actions/runs/<id>"`: `updated_at − run_started_at` for the last 3 green `main` runs of `ci.yml` |
| B5 | CI job times: `fmt` · `deny` · `lint` · `test` · `build` | 14 · 15 · 22 · 32 · 47 s | 3 (fmt 13–16, deny 14–16, lint 20–31, test 24–94, build 42–52 s) | 2026-12-10 | `gha` | `gh api "repos/tinkworks/reseetz/actions/runs/<id>/jobs"`: `completed_at − started_at` per job, same 3 runs as B4 |
| B6 | Desktop: clean `cargo test --no-run` (dependencies already downloaded), before → after `[profile.test.package."*"] opt-level = 0` | 264.2 s → 75.4 s wall; 966 → 245 CPU-s (user + sys) | 3 each, interleaved (before 260.2–265.6 s, 961–975 CPU-s; after 74.8–78.3 s, 230–245 CPU-s) | 2026-12-12 | `cloud-4` | in `desktop/`, with `libxkbcommon-dev libwayland-dev` installed and `CARGO_INCREMENTAL=0`, per manifest: `cargo clean -q && time cargo test --no-run -q` (bash `time`: real, user + sys) |
| B7 | Desktop: `cargo test` after B6's build (5 headless view and backend tests), before → after | 0.27 s → 0.43 s | 3 each (before 0.26–0.28 s; after 0.42–0.45 s) | 2026-12-12 | `cloud-4` | as B6, then `time cargo test -q` |
| B8 | `cargo test --workspace --no-run` after a one-line edit in `reseetz-core`: dev `codegen-units = 16` (now the default) against cargo's default (256 units for our incremental crates, 16 for dependencies) | 1.81 s (cargo's default: 4.04 s) | 15 each, 5 rounds alternated (16: 1.03–4.10 s; default: 1.99–8.78 s); 16 units had the lower median in every round; load 57–66 on 16 CPUs | 2026-12-12 | `m3max-busy` | on `2588060` (before the change): `CARGO_BUILD_JOBS=16 scripts/bench-variants.sh -r 5 -n 3 -p 'echo "// b $RANDOM" >> crates/reseetz-core/src/lib.rs' -c 'git checkout -q -- crates/reseetz-core/src/lib.rs' -- 'cargo test --workspace --no-run -q' -- RESEETZ_DEFAULT=1 CARGO_PROFILE_DEV_CODEGEN_UNITS=16` (`RESEETZ_DEFAULT=1` sets nothing) |
| B9 | Every test binary rebuilt after touching `reseetz-core` (all features), by linker: rust-lld (the x86_64 Linux default) · mold 2.30 | 3.26 · 3.48 s | 5 each, interleaved (3.07–3.43 · 3.24–4.53 s) | 2026-12-12 | `cloud-4` | `touch crates/reseetz-core/src/lib.rs && cargo test --workspace --all-features --no-run -q`, mold with `RUSTFLAGS='-C link-arg=-fuse-ld=mold'`, each in its own warm target dir |
| B10 | Every test, already built (221 tests, 17 binaries), quiet host, by runner: `cargo t` (nextest, a process per test, 4 threads) · nextest at 2× cores (8 threads) · `cargo test --workspace` (libtest, one binary after another) | 5.57 · 5.21 · 6.67 s wall; 12.4 · 12.3 · 10.6 CPU-s | 5 each, grouped by runner (5.28–6.05 · 4.99–5.50 · 6.14–7.35 s); load 2.0–2.2 on 4 CPUs | 2026-12-13 | `cloud-4` | after `cargo nextest run --no-run && cargo test --workspace --no-run`: `hyperfine --warmup 1 --runs 5 'cargo nextest run --no-fail-fast' 'cargo nextest run --no-fail-fast --test-threads 8' 'cargo test --workspace -q'` (wall and CPU from its `--export-json`) |
| B11 | As B10, on a loaded host: `cargo t` · nextest at 8 threads · `cargo test --workspace` | 17.83 · 14.67 · 19.46 s wall; 12.0 · 12.1 · 10.2 CPU-s | 5 each, grouped by runner (17.54–18.60 · 14.31–15.34 · 19.04–19.49 s); load 5.2 rising to 14.8 on 4 CPUs | 2026-12-13 | `cloud-4` | as B10, with `scripts/stress.sh`'s shell burner running (8 `while :; do :; done` and 4 `while :; do /bin/true; done` loops), started 20 s before |

## Sizes

| Row | Measure | Value | Runs | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| S1 | Rune git dependency on disk once fetched (rev `7a70745`) | 259 MB (112 MB source, 148 MB git objects) | 1 (a size, not a timing) | 2026-12-10 | `cloud-4` | `cd desktop && cargo fetch && du -sh ~/.cargo/git/checkouts/rune-*/7a70745` |
| S2 | Root `target/` of a fresh worktree after `cargo c` | 256 MB (81 MB `incremental/`) | 1 (a size, not a timing) | 2026-12-11 | `cloud-4` | `git worktree add <dir> origin/main`, then in `<dir>` `cargo c && du -sb target && du -sbc target/*/incremental` |
| S3 | Root `target/` after S2, then building every test (what `cargo t` adds) | 1.19 GB (470 MB `incremental/`) | 1 (a size, not a timing) | 2026-12-11 | `cloud-4` | as S2, then `cargo nextest run --no-run` |
| S4 | Root `target/` after S3, then a release `reseetz` | 1.71 GB (609 MB `incremental/`) | 1 (a size, not a timing) | 2026-12-11 | `cloud-4` | as S3, then `cargo build --release -p reseetz` |
| S5 | `desktop/target/` of the same worktree after `cargo check --all-targets` | 626 MB | 1 (a size, not a timing) | 2026-12-11 | `cloud-4` | in `<dir>/desktop`: `cargo check --all-targets && du -sb target` |
| S6 | Root `target/` of a fresh clone after `scripts/check.sh` in low-disk mode (fmt, clippy, deny, every test built and run; 2 build jobs) | 629 MB (no `incremental/`) | 1 (a size, not a timing) | 2026-12-12 | `cloud-4` | `RESEETZ_LOW_DISK=1 RESEETZ_LOW_DISK_MEM_KB=4194304 scripts/check.sh && du -sb target` |
| S7 | `scripts/check.sh` of a fresh clone in a 4 GiB memory cgroup on 4 CPUs, with `target/` and `CARGO_HOME` on a 10 GB filesystem; the mode switched on by detection (no `RESEETZ_LOW_DISK`), 2 build jobs: peak memory · disk used | 1.77 GB (cgroup peak, page cache included; no OOM, `failcnt` 0) · 1.03 GB (629 MB `target/`, 328 MB `CARGO_HOME`; the 1.3 GB toolchain lives outside) | 1 (a size, not a timing) | 2026-12-13 | `cloud-4b` | a 10 GB ext4 loop file mounted at `/mnt/vm10`, cgroup v1 `memory.limit_in_bytes=4294967296`; in that cgroup, `git clone` to `/mnt/vm10/reseetz`, then `CARGO_HOME=/mnt/vm10/cargo-home taskset -c 0-3 scripts/check.sh`, read `memory.max_usage_in_bytes` and `df -B1 /mnt/vm10` |

## Runtime

`reseetz serve` and `reseetz loadgen` from one release build (`cargo build --release -p reseetz`), on the same
host, `GET /healthz`, 32 workers, 10 s per run.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| R1 | HTTP/1.1, plaintext | 82,491 req/s, p99 1.08 ms | 3 (80,171–84,750 req/s; p99 1.01–1.15 ms) | 2026-12-10 | `cloud-4` | `reseetz serve --addr 127.0.0.1:18080` and `reseetz loadgen -c 32 -d 10s --json --http1 http://127.0.0.1:18080/healthz` |
| R2 | HTTP/2, plaintext (h2c) | 45,206 req/s, p99 1.58 ms | 3 (45,157–46,017 req/s; p99 1.54–1.63 ms) | 2026-12-10 | `cloud-4` | as R1, with `--h2c` instead of `--http1` |
| R3 | HTTP/2 over TLS (ALPN, self-signed) | 43,541 req/s, p99 1.67 ms | 3 (43,277–44,583 req/s; p99 1.59–1.72 ms) | 2026-12-10 | `cloud-4` | `reseetz serve --addr 127.0.0.1:18443 --self-signed` and `reseetz loadgen -c 32 -d 10s --json -k https://127.0.0.1:18443/healthz` |

## CI wall time

Where a pull request's CI time goes, from a week of this repository's runs (2026-12-05 to
2026-12-12: 162 runs of CI, Web, Miri and Release; 843 jobs). Fetch with
`tools/ci-spikes/scripts/fetch-ci.sh <dir> 2026-12-05`, then `stages.py`, `wall.py` and
`logsplit.py <dir>` from the same directory. Stage times come from the job steps (whole seconds)
and, for toolchain, cache restore, compile and test execution, from the job logs (sub-second).
Green runs only; "warm" means `rust-cache` restored a full match. Analysis in
[ci-in-one-second.md](research/ci-in-one-second.md).

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| C1 | PR wall time, `ci.yml`: run created to last job done, before the slow jobs left PRs | 50.5 s | 40 (34–99 s, p90 88 s) | 2026-12-12 | `gha` | `wall.py <dir>` |
| C2 | PR wall time, `web.yml` (then the slowest PR workflow), with `e2e` still on PRs | 75 s | 41 (50–213 s, p90 160 s) | 2026-12-12 | `gha` | `wall.py <dir>` |
| C3 | Floor of a GitHub-hosted job: fastest run-created-to-job-done of any job; job queue time | 5 s fastest; queue 2 s median | 843 jobs (queue p90 5 s) | 2026-12-12 | `gha` | `wall.py <dir>`; queue is `started_at − created_at` per job |
| C4 | PR `test` job, whole job | 32 s | 40 (23–64 s) | 2026-12-12 | `gha` | `stages.py <dir>` |
| C5 | PR `test` job by stage, warm: queue · set up · checkout · toolchain install · cache restore (185 MB) · compile · test execution · cache save · upload and teardown | 2 · 1.5 · 1 · 8.6 · 3.6 · 7.4 · 1.1 · 0 · 1 s | 36–40 (toolchain 6.6–10.8, restore 1.9–8.5, compile 5.3–10.3, tests 0.2–2.3 s) | 2026-12-12 | `gha` | `stages.py <dir>` and `logsplit.py <dir>` |
| C6 | Workspace units the warm PR `test` job recompiles (dependencies come from the cache, workspace crates never do) | 12 of 12 workspace units, 0 dependencies | 36 | 2026-12-12 | `gha` | `logsplit.py <dir>`: `Compiling` lines under the checkout |
| C7 | `build` job, while PRs still ran it (then the usual critical path): release compile of `reseetz` | 23.9 s of a 41.5 s job | 36 (16.2–26.4 s) | 2026-12-12 | `gha` | `logsplit.py <dir>` |
| C8 | `e2e` job (Web), while PRs still ran it: Playwright browser install step | 23 s of a 71 s job | 41 (up to 166 s) | 2026-12-12 | `gha` | `stages.py <dir>` step table |
| C9 | Push to main, `ci.yml` wall time (how long main's backstop takes to judge a merge, before coalescing) | 52 s | 13 (37–107 s, p90 98 s) | 2026-12-12 | `gha` | `wall.py <dir>` |
| C10 | Pinned toolchain in the PR `test` job: `rustup` install (before) vs restore from `.github/actions/toolchain`'s cache, then `rustup show active-toolchain` (after, #103) | 8.0 s → 3.5 s | before 5 PR runs on main's code, 2026-12-12 23:07–23:27 UTC (7–11 s); after 6 runs of #142, 2026-12-12 23:49 to 2026-12-13 00:58 UTC (3–5 s) | 2026-12-13 | `gha` | `steps.py test rustup --workflow ci.yml --sha 17d5e28 eab266a d411403 b99d280 d99a80d`; `steps.py test toolchain --workflow ci.yml --sha 15a4db4 da16a38 19b7da6 78130e0 3481458 eb1bfb4` |
| C12 | `integration` leg (Postgres + Valkey), measured on PRs before #149 moved it to main, sum of its steps: job `services:` (before) vs `scripts/ci/services.sh` started in the background (after, #103). The services' own steps: "Initialize containers" + "Stop containers" 17.5 s before (10–23 s); `start` + `wait` 0 s after (0–1 s) | 47.5 s → 35 s | before 20 legs of 5 PR runs on main's code, 2026-12-12 23:07–23:27 UTC (42–56 s); after 16 legs of this PR's 4 runs, 2026-12-13 00:12–00:58 UTC (27–38 s) | 2026-12-13 | `gha` | `steps.py integration "" --workflow ci.yml --sha 17d5e28 eab266a d411403 b99d280 d99a80d`; the same with `--sha 0fffd15 af09228 1c2343c a193467`; step filters `"Initialize containers,Stop containers"`, `"services.sh"` |
| C21 | The PR jobs' own commands (`fmt`, `scripts`, `lint`, `deny`, `test`), all at once in a fresh pool VM with main's build in it, after an edit in `reseetz-core`: all · slowest (`lint`) · `test` · booting the VM, which happens before the run. Without GitHub's part: noticing the run, starting runners, checkout, reporting | 11.4 · 11.4 · 9.4 · 9.1 s | 3 (11.1–11.5 · 11.1–11.5 · 9.4–9.8 · 9.1–9.1 s) | 2026-12-12 | `vm-8` | `scripts/ci/vm.py bake`, then `scripts/ci/vm.py bench` |
| C22 | PR wall time, `ci.yml`, since the slow jobs left PRs: run created to run updated | 55 s | 10 green (48–70 s), 2026-12-13 03:00–03:38 UTC | 2026-12-13 | `gha` | `gh run list --workflow CI --event pull_request --json conclusion,createdAt,updatedAt` |
| C23 | PR `lint` job, its macOS and Windows clippy steps: each installs its target first (before) vs both targets downloading since the cache restore (after) | 12 s → 6 s | before 11 PR runs, 2026-12-13 03:14–04:13 UTC (10–15 s); after 3 runs of #159 (6–8 s) | 2026-12-13 | `gha` | `steps.py lint cross-clippy --workflow ci.yml --sha 65ff88e 2bcbbc0 aa026bb 4f455ff af02539 de04a29 c15ae6e 7bfe74b 734790a 96a5ef0 252f5db`; the same with `--sha 0a070d1 0b02076 9ef57e4`, less its `--prefetch` step (0 s) |
| C24 | PR `scripts` job, its `install-action` step: replaces the image's shellcheck (before) vs keeps it at the pinned version (after) | 6 s → 1 s | before 11 PR runs, 2026-12-13 03:14–04:13 UTC (5–19 s); after 3 runs of #159 (1 s each) | 2026-12-13 | `gha` | `steps.py scripts taiki-e/install-action --workflow ci.yml --sha 65ff88e 2bcbbc0 aa026bb 4f455ff af02539 de04a29 c15ae6e 7bfe74b 734790a 96a5ef0 252f5db`; the same with `--sha 0a070d1 0b02076 9ef57e4` |
| C25 | PR `ci.yml` critical path after #142, #143 and #149, by job (started to done): `lint` · `test` · `scripts`. `lint` is now the slowest; its four `clippy` runs and `cargo doc` take 23 s of it (18–29 s), `test`'s nextest step 14 s (12–17 s). Each job still rebuilds every workspace crate (C6): `scripts/ci/workspace-cache.sh` (#103, L15) restores them from main's last entry once main has saved one | 35 · 31 · 31 s | 13 green PR runs that built Rust, 2026-12-13 03:17–04:55 UTC (30–42 · 23–37 · 13–48 s) | 2026-12-13 | `gha` | `steps.py <job> "" --workflow ci.yml --sha a31fbc6 606bc9f c6d276b 252f5db 96a5ef0 734790a 7bfe74b c15ae6e de04a29 af02539 4f455ff aa026bb 2bcbbc0`; the stages with step filters `"clippy,cargo doc"` and `"leak-check"` |
| C32 | PR `ci.yml` critical path, #103's start vs its end: run created to last job done · the slowest job, started to done · the `test` job. Before, PRs still ran `build`, `coverage` and `integration`, and `build` was the slowest in 23 of 40 runs (C1, C7, C4). After #142 (toolchain and Playwright caches, C10), #143 (C12), #149 (the slow jobs to main), #160 (L14), #163 (workspace crates in `lint` and `test`, L15), #209 (ci-setup, C31) and #214 (workspace crates in `cross`, L17). The slowest job is now `test`, `static` or `cross` (4 · 4 · 3 of 11), and `static`, which builds nothing, has the highest floor (14–21 s). The research doc derived about 16 s for `test` without the toolchain install and the recompile | 50.5 · 41.5 · 32 s → 32 · 20 · 18 s | before 40 green PR runs, 2026-12-05 to 2026-12-12 (34–99 s · `build` 41.5 s median · 23–64 s); after the first attempts of 11 green PR runs, all those created after #209 merged, 2026-12-13 11:33–12:31 UTC (26–82 · 17–72 · 13–57 s; the two largest are the first two runs after that merge, 78 and 82 s) | 2026-12-13 | `gha` | before: C1, C7 and C4's commands; after: `python3 -I tools/ci-spikes/scripts/critpath.py 49104415860 49104477247 49104886254 49105020681 49105083676 49105528582 49107885490 49108913710 49109058392 49109100151 49109769828` |
| C26 | `integration` on main, runner time per run, sum of its steps: four jobs that each build and test one Postgres major (before) vs one job that builds once and tests all four (after) | 130 s on 4 runners → 37 s on 1 | before 6 main runs, 2026-12-13 04:40–06:05 UTC (126–151 s per run; one job 29–39 s; pushes, which may also save the cache); after 3 dispatched runs of the branch, 2026-12-13 06:21 UTC (37–40 s; dispatches never save it) | 2026-12-13 | `gha` | `steps.py integration "" --workflow ci.yml --sha e613329 af41e13 ada07ad 2d33b51 cb01bd8 dc39fc9`, summed per commit; the same with `--sha e088d16` |
| C27 | The PR checks that build nothing, runner time per run, sum of their steps: `fmt`, `scripts` and `deny` as three jobs (before) vs one `static` job that runs them at the same time (after). A pull request's `ci.yml` uses 7 runners before, 5 after | 32 s on 3 runners → 17 s on 1 | before 5 PR runs, 2026-12-13 07:38–08:22 UTC (29–40 s; the slowest of the three 15–21 s); after 1 PR run and 3 dispatched runs of the branch, 2026-12-13 08:22–08:30 UTC (15–18 s) | 2026-12-13 | `gha` | `steps.py fmt "" --workflow ci.yml --sha fdfc74c b77184a fd1a2cc 8d40f6e 564c5e7`, the same for `scripts` and `deny`, summed per commit; `steps.py static "" --workflow ci.yml --sha 3bc525a` |
| C28 | PR `lint` job, sum of its steps: with the macOS and Windows clippy (before) vs those two in `cross`, beside it (after). `cross` takes the runner that `semver` held, so a pull request still uses 5 | 32 s → 20 s | before 7 PR runs, 2026-12-13 07:38–09:13 UTC (30–37 s); after 4 attempts of one run of the branch with warm caches (19–23 s; `cross` 20–30 s, loom included) | 2026-12-13 | `gha` | `steps.py lint "" --workflow ci.yml --sha a2b067a c73ac91 ea8b970 824e054 02fe45f b77184a fdfc74c`; [run 49092537602](https://github.com/tinkworks/reseetz/actions/runs/49092537602), attempts 2–5, the jobs' step times summed the same way |
| C29 | `cargo nextest run` in CI, everything built, nextest's own time: its two longest tests start late (before) vs first (after) | 4.5 s → 3.1 s | 20 runs each, 4 on each of 5 runners (3.3–5.8 s → 2.5–4.2 s) | 2026-12-13 | `gha` | `cargo nextest run --locked --cargo-profile ci --profile ci`, four times after the build, with and without the `priority` override in `.config/nextest.toml` ([run 49093143769](https://github.com/tinkworks/reseetz/actions/runs/49093143769)) |
| C30 | PR that changes only scripts or workflows no Rust job runs and no test reads, `ci.yml`, run created to last job done: `lint`, `cross` and `test` run (before) vs their steps skip (after). Runner time of all jobs: 98 s → 45 s | 44 s → 29 s | before 6 PR runs, 2026-12-13 09:06–10:15 UTC (38–50 s; runner time 97–109 s); after 3 PR runs that skipped them under the older rules, for docs and skills, 2026-12-13 08:50–10:22 UTC (26–39 s; 40–46 s) | 2026-12-13 | `gha` | `gh api repos/tinkworks/reseetz/actions/runs/<id>/jobs`, latest `completed_at` less the run's `created_at`: before 49097116668 49096128994 49092493563 49092225771 49091002737 49090748276; after 49097799048 49097269814 49089286131 |
| C31 | A pull request's `static`, `lint`, `cross` and `test`, getting ready: the code, the toolchain and the dependencies one after another, with `actions/checkout`, the toolchain's cache and `Swatinem/rust-cache` (before) vs at the same time, with `tinkworks/ci-setup` 0.1.0 (after). Then the slowest of the four jobs, start to end, and the four jobs' runner time | 4.5 · 7 · 8 · 9 s → 3 · 3 · 3 · 4 s; slowest job 26.5 s → 20 s; runner time 85 s → 69 s | before 6 PR runs, 2026-12-13 10:32–10:49 UTC (4–12 · 6–10 · 7–16 · 6–15 s; 23–31 s; 78–94 s); after 5 attempts of one PR run, 11:27–11:32 UTC, every cache hit (2–3 · 2–6 · 3–8 · 2–6 s; 18–23 s; 59–73 s) | 2026-12-13 | `gha` | `steps.py <job> actions/checkout,actions/toolchain,prefetch,rust-cache --workflow ci.yml --sha e634ed5 f688e0d 54f3793 3d9232a 855543c 44073e4`, less the steps called "Post", which it counts too; [run 49103885103](https://github.com/tinkworks/reseetz/actions/runs/49103885103), attempts 1–5, its `ci-setup` step; whole jobs from the jobs API's `started_at` and `completed_at` |
| C33 | After a changed profile that leaves `Cargo.lock` alone, each run until the next new lockfile: getting ready plus `cargo test --no-run`, with `tinkworks/ci-setup` 0.1.0 (before) vs 0.2.0, whose key covers the manifests (after). Then what 0.2.0 costs every pull request: `static`, `lint`, `cross` and `test` getting ready, and the slowest of the four jobs | 32 s → 15 s, crates rebuilt 127 → 0; getting ready 1.8 · 2.0 · 2.4 · 1.9 s → 1.8 · 1.9 · 2.7 · 2.2 s; slowest job 19 s → 19 s | 5 runs each, the change being commit `0d320cb`; then 15 attempts each of two PR runs, in turn, every cache there (1.2–2.6 · 1.4–3.2 · 1.7–3.4 · 1.6–6.4 s → 1.2–6.3 · 1.3–3.4 · 1.5–6.8 · 1.6–3.3 s; 16–21 s → 16–25 s) | 2026-12-13 | `gha` | `cargo test --locked --profile ci --no-run` after ci-setup, jobs `later` of [run 49108123655](https://github.com/tinkworks/ci-setup/actions/runs/49108123655); the line `ci-setup: ready` in the logs of runs [49109769828](https://github.com/tinkworks/reseetz/actions/runs/49109769828) and [49109901227](https://github.com/tinkworks/reseetz/actions/runs/49109901227), attempts 1–15, and the jobs API's `started_at` and `completed_at` |
| C34 | PR `ci.yml` time to green, #178 (the checks that build nothing share one runner; a pull request's runners 7 → 5): first job created to `ci` done · p90. `lint` or `test` finished last in most runs (42 of 55 before, 17 of 21 after). Shared GitHub runners, so runner load moves it: the medians differ by 7 s while the ranges overlap, and other CI changes landed in the window before. C27 has the runner time that #178 saves | 53 s → 46 s · 161 s → 96 s | before 55 green PR runs, 49059482864–49087494978, 2026-12-13 03:02–08:31 UTC, from #149's merge to #178's (33–505 s); after 21 green PR runs, 49087646091–49094010425, 08:32–09:41 UTC, up to #196's merge (29–172 s) | 2026-12-13 | `gha` | `scripts/ci/pr-wall-time.py --from DIR --json`, DIR holding `gh api --paginate 'repos/tinkworks/reseetz/actions/workflows/ci.yml/runs?event=pull_request&status=success&per_page=100&created=%3E%3D2026-12-13'` as `runs.json` and each run's `jobs?filter=latest` as `jobs-<id>.json`; `--runs`/`--since` read the latest runs, so a past window needs the saved files |

## CI work, locally

The PR `test` job's commands on one machine, cold and warm (main at `36342b5`). Script:
`OUT=<dir> tools/ci-spikes/scripts/local-bench.sh` from a clean worktree; summarize with
`python3 -I tools/ci-spikes/scripts/hf.py <dir>/*.json`. `T` below is
`cargo nextest run --locked --cargo-profile ci --profile ci` with `CARGO_INCREMENTAL=0`, as CI runs it.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| L1 | `T` from an empty `target/` (dependencies downloaded) | 34.6 s | 3 (33.6–35.3 s) | 2026-12-12 | `cloud-4b` | `hyperfine --runs 3 --prepare 'cargo clean -q' T` |
| L2 | `T` with dependencies built and workspace crates not ("CI-warm", what `rust-cache` restores) | 10.5 s | 5 (10.0–11.2 s) | 2026-12-12 | `cloud-4b` | as L1 with `--prepare 'cargo clean -q --profile ci -p <each workspace crate>'` |
| L3 | `T` with nothing to rebuild | 3.07 s | 5 (2.99–3.45 s) | 2026-12-12 | `cloud-4b` | `hyperfine --runs 5 --warmup 1 T` |
| L4 | Test execution alone (nextest's `Summary`) | 2.15 s | 5 (2.04–2.42 s) | 2026-12-12 | `cloud-4b` | `T`, five times, `grep 'Summary \['` |
| L5 | Slowest single test (`e2e::version_decides_release_skip_or_dry_run`, which runs release scripts against scratch git repositories) | 1.18 s | 5 (1.06–1.21 s) | 2026-12-12 | `cloud-4b` | `T`, then the largest `time` in `target/nextest/ci/junit.xml` |
| L14 | Slowest release-script test, before · after #103 split `version_decides_release_skip_or_dry_run` (4 tests) and `publish_skips_crates_on_the_index_and_a_rerun_publishes_nothing` (3 tests), one scratch repository each, so nextest runs them in parallel. The suite's slowest test is now `reseetz-tunnel` `streams_open_and_close_without_leaks` (median 2.11 s, 1.89–2.78 s over these 10 runs), so test execution (nextest's `Summary`, as L4) did not improve: 4.12 → 4.47 s | 1.15 → 0.56 s | 5 each (1.14–1.24 · 0.52–0.57 s) | 2026-12-13 | `cloud-4b` | `T` five times on main `dc39fc9` and on this change, after one warm-up run; per run, the largest `time` in `target/nextest/ci/junit.xml` among `reseetz::e2e` tests named `version_*` or `publish_*` |
| L18 | `T` on a pull request whose changes leave the release scripts' inputs alone, with all tests · without the 14 e2e release-script tests (`release=false` in `scripts/ci/changes.sh`, #152): whole run · test execution (nextest's `Summary`, as L4). The suite's slowest test runs in parallel with them, so the run saves about a second, not their summed time. This VM's Xeon reports 2.10 GHz | 4.47 · 3.52 s → 3.34 · 2.23 s | 5 each, alternating, after one warm-up of each (4.16–4.67 · 3.22–3.62 s → 3.04–3.69 · 2.05–2.63 s) | 2026-12-13 | `cloud-4b` | `T`, and `T -E` with the filter of the `test` job's nextest step in `.github/workflows/ci.yml`, on main `1c94e36` plus this change, nothing to rebuild; wall time with `date`, then `grep 'Summary \['` |
| L15 | A PR job's build after a one-line edit, CI-warm (dependencies restored, workspace crates not) · with the workspace crates restored by `scripts/ci/workspace-cache.sh unpack` from main's build (#103), each after a fresh checkout's mtimes: `cargo test --no-run` (what `test` compiles) and `cargo clippy --all-targets` (the first of `lint`'s five) after an edit in `apps/reseetz` · in `reseetz-core`, which every other crate depends on, so the cache saves nothing there. Unpack itself: 0.2 s | test build 8.3 → 3.1 s, clippy 2.5 → 1.3 s · test build 8.3 → 8.0 s, clippy 2.6 → 2.6 s | 3 each (8.1–8.4 → 3.1–3.3 · 1.3–1.3; 8.2–8.4 → 7.7–8.0 · 2.6–2.7 s) | 2026-12-13 | `cloud-4b` | on main `ada07ad`: build both, `workspace-cache.sh pack <dir>`; per run, delete the packed files from `target/`, `touch` every tracked file, edit and `git add` one file, then `workspace-cache.sh unpack <dir>` (with) or not (without), and time `cargo clippy --locked --all-targets --profile ci -- -D warnings` then `cargo test --locked --no-run --profile ci` |
| L16 | Share of the workspace's `.rs` source a PR rebuilds with the workspace-crate cache (L15), replayed on main's history: each of main's commits that touches a crate or manifest stands for a PR, its entry saved 0 · 1 · 3 · 5 merges before it (main's runs coalesce). Shown: PRs that rebuild half or less · full builds (a manifest, the lockfile, `.cargo/` or the toolchain changed since the entry). The median PR rebuilds everything at every lag: `apps/reseetz` (31% of the source) depends on every crate, and half the commits changed a manifest | 30% · 26 full; 20% · 33; 12% · 40; 4% · 46 | 50 commits of 87 (main's whole first-parent history, 2026-11-21 to `af41e13`) | 2026-12-13 | `cloud-4b` | `python3 -I tools/ci-spikes/scripts/replay-rebuild.py 150` in a full clone (today's crate layout, an approximation for older commits) |
| L17 | `cross`'s two lints after a one-line edit, CI-warm (dependencies restored, workspace crates not) · with the workspace crates for both targets restored by `scripts/ci/workspace-cache.sh unpack` from main's build (#103), each after a fresh checkout's mtimes: `aarch64-apple-darwin` then `x86_64-pc-windows-msvc` clippy, after an edit in `apps/reseetz` · in `reseetz-core`, which every other crate depends on. The entry: 8.4 MB; unpack 0.04–0.07 s | apps/reseetz 7.3 → 3.7 s · reseetz-core 8.0 → 7.2 s | 3 each (7.1–8.0 → 3.3–3.8 · 7.6–9.0 → 6.5–8.1 s) | 2026-12-13 | `cloud-4b` | on main `fe0870a`: both `scripts/cross-clippy.sh <target> --locked --all-features --profile ci`, then `workspace-cache.sh pack <dir>`; per run, delete the packed files from `target/`, `touch` every tracked file, append a comment line to `apps/reseetz/src/main.rs` or `crates/reseetz-core/src/lib.rs` and `git add` it, then `workspace-cache.sh unpack <dir>` (with) or not (without), and time the two `cross-clippy.sh` runs |
| L6 | `T` after a one-line edit: `reseetz-core` · `reseetz-tokens` | 9.37 · 7.63 s | 5 each (9.00–10.13 · 7.51–8.86 s) | 2026-12-12 | `cloud-4b` | as B2, timing `T` |
| L7 | CI-warm `cargo test --no-run --timings`: whole build; the `reseetz` app's bin, bin tests and `e2e` (in parallel, at the end) | 7.3 s; 3.8–4.0 s each | 1 (a breakdown, not a comparison) | 2026-12-12 | `cloud-4b` | `cargo test --no-run --locked --profile ci --workspace --timings` after L2's prepare; read `UNIT_DATA` in `target/cargo-timings/cargo-timing.html` |
| L8 | Cold `cargo test --no-run --timings`: whole build; `rustls` (opt-level 2 in dev); first workspace crate starts at | 30.9 s; 15.4 s; 12.0 s | 1 (a breakdown, not a comparison) | 2026-12-12 | `cloud-4b` | as L7 after `cargo clean` |
| L9 | CI-warm `T` by linker: bfd · lld · mold | 10.78 · 9.40 · 10.05 s | 5 each (10.35–11.41 · 8.96–10.09 · 9.05–10.91 s) | 2026-12-12 | `cloud-4b` | as L2 with `RESEETZ_LD=bfd`, `lld`, `mold` through `tools/ci-spikes/scripts/timed-cc` as the linker |
| L10 | Time spent linking in one CI-warm build (15 links, summed): bfd · lld · mold | 6.72 · 1.50 · 1.49 s | 6 each (6.36–7.14 · 1.41–1.72 · 1.26–1.81 s) | 2026-12-12 | `cloud-4b` | L9's runs, `RESEETZ_LINKLOG` written by `timed-cc` |
| L11 | Toolchain install from nothing (`rustup toolchain install 1.99.1 --profile minimal -c clippy,rustfmt`) | 10.0 s | 3 (9.7–13.7 s) | 2026-12-12 | `cloud-4b` | `hyperfine --runs 3 --prepare 'rm -rf <home>' 'env RUSTUP_HOME=<home> rustup toolchain install …'` |
| L12 | `cargo fmt --all --check` · `cargo deny --locked check` (advisory DB already fetched) · CI-warm `cargo clippy --all-targets --profile ci` | 0.21 · 0.59 · 2.53 s | 5 · 5 · 3 (0.19–0.22 · 0.52–0.65 · 2.16–2.77 s) | 2026-12-12 | `cloud-4b` | `local-bench.sh` |
| L13 | Always-warm machine (dev profile, incremental on, `cargo nextest run`) after a one-line edit: `reseetz-core`, all tests · `reseetz-tokens`, all tests · `reseetz-tokens`, impacted packages only | 4.58 · 3.91 · 4.08 s | 5 each (4.23–5.26 · 3.56–4.16 · 3.76–4.31 s) | 2026-12-12 | `cloud-4b` | `local-bench.sh`, last block |

## Fast-check spikes

Throwaway prototypes in `tools/ci-spikes` (its own workspace, not built by CI): `cargo build
--release` there, then the commands below from a checkout of main at `36342b5`.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| K1 | `test` job input key from git blob ids (`git ls-tree -r`, 164 inputs of 243 tracked files, SHA-256 over the list): warm · page cache dropped | 3.08 · 14.3 ms | 20 · 5 (2.95–3.50 · 13.7–16.7 ms) | 2026-12-12 | `cloud-4b` | `hyperfine -N ci-key`; cold with `--prepare 'sync; echo 3 > /proc/sys/vm/drop_caches'` |
| K2 | The same key reading and hashing every input file instead: warm · page cache dropped | 4.39 · 24.8 ms | 20 · 5 (4.13–5.67 · 24.5–28.4 ms) | 2026-12-12 | `cloud-4b` | as K1, `ci-key --read-files` |
| K3 | Verify an Ed25519 attestation of `(key, checks, tools, result)` in a fresh process (ring) | 1.27 ms | 50 (1.16–1.90 ms) | 2026-12-12 | `cloud-4b` | `hyperfine -N 'attest verify <pub> <sig> <key> fmt,lint,test <tools>'` |
| K4 | GitHub REST through `gh`: recursive tree of a commit · a commit's check runs · `gh --version` (process floor) | 310 · 338 · 30 ms | 10 each (299–393 · 319–381 · 29–35 ms) | 2026-12-12 | `cloud-4b` | `hyperfine -N 'gh api repos/tinkworks/reseetz/git/trees/<tree>?recursive=1 --silent' …` |
| K5 | Tests that read repository files at run time, and the distinct paths they read | 17 of 119 tests; 162 paths (107 under `crates/`, 32 `apps/`, 10 `scripts/`, 7 `desktop/`, 3 `sql/`, `README.md`, `docs/benchmarks.md`, `Cargo.toml`) | 1 (a census, not a timing) | 2026-12-12 | `cloud-4b` | `OUT=<dir> tools/ci-spikes/scripts/trace-reads.sh` (strace of `T`) |
| K6 | Share of tests a classifier selects, over main's 37 commits and 3 open PRs, median: crate graph only · crate graph, anything else outside a crate = everything · crate graph plus traced run-time reads | 3% · 95% · 82% | 40 changes (a replay, not a timing) | 2026-12-12 | `cloud-4b` | as K5, with every `<parent>..<commit>` of main and `<merge-base>..<head>` of PRs 97, 78, 84 |
| K7 | Changes where the crate-graph-only classifier skips a test that reads a changed file at run time | 17 of 40 | 40 (a replay) | 2026-12-12 | `cloud-4b` | as K6 |

## One target at a time

How long one named thing takes: one crate, one test, one fast PR check. Dependencies are built and
nothing else is. U1–U9 and U11 come from `tools/ci-spikes/scripts/one-target-bench.sh <group>`, run from a clean
checkout of main at `6b34723`; an edit there is a real function-body change.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| U1 | Type-check one crate after editing a function in it: `reseetz-core` · `reseetz` | 0.098 · 0.225 s | 10 each (0.091–0.144 · 0.210–0.320 s) | 2026-12-12 | `vm-4` | `one-target-bench.sh dev` |
| U2 | Type-check the whole workspace after editing a function in `reseetz-core` · with nothing changed | 0.60 · 0.12 s | 10 each (0.55–0.81 · 0.12–0.80 s) | 2026-12-12 | `vm-4` | as U1 |
| U3 | Compile and run one unit test after editing a function in its crate: `reseetz-core` · `reseetz` | 0.32 · 0.45 s | 10 each (0.24–0.63 · 0.39–0.70 s) | 2026-12-12 | `vm-4` | as U1 |
| U4 | Compile and run one e2e test after editing: the test file · the app · `reseetz-core` | 0.63 · 0.67 · 1.19 s | 10 each (0.51–0.78 · 0.60–0.78 · 1.08–2.30 s) | 2026-12-12 | `vm-4` | as U1 |
| U5 | Clippy, all targets, after editing a function: `reseetz-core` alone · `reseetz` alone · workspace after `reseetz-core` | 0.23 · 0.44 · 1.06 s | 10 each (0.20–0.27 · 0.41–0.54 · 0.90–6.07 s) | 2026-12-12 | `vm-4` | `one-target-bench.sh lint` |
| U6 | A whole fast PR check, all parts at once (rustfmt on the file, `check-unsafe.sh`, clippy on the crate, all the crate's unit tests): `reseetz-core` changed · `reseetz` changed | 0.30 · 0.46 s | 10 each (0.29–0.38 · 0.43–0.50 s) | 2026-12-12 | `vm-4` | `one-target-bench.sh pr` |
| U7 | One test under the `ci` profile as it is (incremental off): `reseetz-core` unit · `reseetz` unit · e2e after a test edit · e2e after an `reseetz-core` edit | 1.04 · 0.83 · 1.83 · 3.37 s | 10 each (0.76–1.28 · 0.71–0.92 · 1.67–2.05 · 3.17–4.77 s) | 2026-12-12 | `vm-4` | `one-target-bench.sh ci` |
| U8 | As U7 with incremental on | 0.24 · 0.38 · 0.53 · 1.02 s | 10 each (0.22–0.38 · 0.36–0.38 · 0.48–0.63 · 0.97–1.89 s) | 2026-12-12 | `vm-4` | as U7 (`CARGO_PROFILE_CI_INCREMENTAL=true`) |
| U9 | One test right after a checkout (every source file has a new mtime, contents unchanged), `ci` profile, `reseetz-core` unit · `reseetz` unit · e2e: incremental off; on | 0.75 · 2.09 · 3.33 s; 0.21 · 0.66 · 0.86 s | 10 each (0.69–0.92 · 1.92–2.93 · 3.08–3.51; 0.21–0.22 · 0.62–0.79 · 0.81–2.31 s) | 2026-12-12 | `vm-4` | `one-target-bench.sh checkout` |
| U10 | `T` (above) with dependencies built and workspace crates not, to compare this machine with `gha` | 5.10 s | 3 (5.04–5.11 s) | 2026-12-12 | `vm-4` | as L2 |
| U11 | Test build cache, incremental off · on: size (zstd) and time to unpack | 132 MB, 0.44 s · 291 MB, 0.85 s | 10 each (0.44–0.46 · 0.84–1.99 s) | 2026-12-12 | `vm-4` | as U7 |
| U12 | Run one already-built test, no cargo: `reseetz-core` unit · e2e | 2.2 · 5.1 ms | 20 each (2.1–2.5 · 4.7–5.2 ms) | 2026-12-12 | `m3max-busy` | `hyperfine -N --warmup 1 --runs 20 '<test binary in target/debug/deps> <test path> --exact'` |
| U15 | Build every test binary with nothing changed: `web/dist` missing (a fresh checkout) · present | 850 · 389 ms | 5 each (787–944 · 358–417 ms) | 2026-12-12 | `m3max-busy` | `hyperfine --runs 5 --warmup 1 'cargo nextest run --no-run'`, then again after `mkdir web/dist` |
| U16 | CI's static checks on one large file: actionlint on `ci.yml` · shellcheck on `publish.sh` · rustfmt on `e2e.rs`; `cargo deny check`, whole graph | 105 · 67 · 29 ms; 651 ms | 10 · 10 · 20 · 7 (86–130 · 65–70 · 28–30 · 603–1059 ms) | 2026-12-12 | `m3max-busy` | `hyperfine --warmup 1` on `actionlint .github/workflows/ci.yml`, `shellcheck scripts/release/publish.sh`, `rustfmt --check --edition 2024 apps/reseetz/tests/e2e.rs` (the toolchain's own binary), `cargo deny --locked check` |

## Where an operation's time goes

`scripts/profile-op.sh` ([how it works](development.md#where-an-operations-time-goes)): one release
`reseetz serve` (named frames from its symbols; release strips line tables), seeded with `-u` users; per operation, 200 timed calls over one
keep-alive connection from a Python client (the client's time is included, the same for every
operation), then 2 s of `perf record` on the server while the operation runs back to back. Shares
are of on-CPU samples, by the first categorized frame from the leaf; the four largest are listed.
Each row is 3 runs: the value is the median of the run medians (and p90s), the range is the run
medians'.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| O1 | `GET /healthz`, 50,000 users | median 0.106 ms, p90 0.130 ms; kernel 63% · hyper 13% · routing and middleware 12% · async runtime 9% | 3 × 200 calls (0.086–0.108 ms); load 0.5–1.1 | 2026-12-12 | `cloud-4b` | `scripts/profile-op.sh -u 50000 healthz users-page users-deep users-create`, 3 times |
| O2 | `GET /api/users?pageSize=20` (first page, from the users cache), 50,000 users | median 0.100 ms, p90 0.139 ms; kernel 55% · routing and middleware 17% · hyper 14% · async runtime 6% | 3 × 200 calls (0.095–0.108 ms); load 0.5–1.1 | 2026-12-12 | `cloud-4b` | as O1 |
| O3 | A page near the end of 50,000 users (a new cursor per call, so the cache misses), before the store change | median 0.194 ms, p90 0.256 ms; kernel 33% · store 26% · routing and middleware 12% · hyper 11% | 3 × 200 calls (0.154–0.213 ms); load 0.5–1.1 | 2026-12-12 | `cloud-4b` | as O1, with `crates/reseetz-server/src/store.rs` from `52a4d2d` (main before this change) |
| O4 | `POST /api/users`, 50,000 users | median 0.109 ms, p90 0.143 ms; kernel 61% · routing and middleware 12% · async runtime 11% · hyper 10% | 3 × 200 calls (0.102–0.116 ms); load 0.5–1.1 | 2026-12-12 | `cloud-4b` | as O1 |
| O5 | As O3, 500,000 users, before the store change | median 0.922 ms, p90 1.077 ms; store 80% · kernel 9% · routing and middleware 4% · async runtime 3% | 3 × 200 calls (0.709–0.951 ms); load 1.6–2.4 | 2026-12-12 | `cloud-4b` | `scripts/profile-op.sh -u 500000 users-deep`, 3 times, with `store.rs` as in O3 |
| O6 | As O5, after: `MemoryStore::list` binary-searches for the cursor | median 0.127 ms, p90 0.156 ms; kernel 46% · routing and middleware 16% · hyper 13% · async runtime 6%; store 3% | 3 × 200 calls (0.103–0.128 ms); load 1.4–1.6 | 2026-12-12 | `cloud-4b` | `scripts/profile-op.sh -u 500000 users-deep`, 3 times |
| O7 | As O3, after the store change | median 0.112 ms, p90 0.143 ms; kernel 50% · routing and middleware 15% · hyper 12% · async runtime 8%; store 2% | 3 × 200 calls (0.097–0.124 ms); load 1.3–1.6 | 2026-12-12 | `cloud-4b` | `scripts/profile-op.sh -u 50000 users-deep`, 3 times |

## CLI start-up

One release `reseetz` (`cargo build --release -p reseetz`), each command run as a fresh process with no shell
(hyperfine `-N`), 3 rounds of 200 runs after 20 warm-up runs. `/bin/true` is the process floor on
the same host. Load average was 1.1–1.7. See [CLI cold start](development.md#cli-cold-start).

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| P1 | `reseetz --version`, against `/bin/true` | 1.97 ms (`/bin/true` 1.13 ms) | 600 (1.63–4.76 ms; `/bin/true` 0.88–7.51 ms) | 2026-12-12 | `cloud-4b` | `scripts/cli-start.sh` |
| P2 | `reseetz token issue --sub bench` (a short synchronous command) | 2.06 ms | 600 (1.64–4.82 ms) | 2026-12-12 | `cloud-4b` | `scripts/cli-start.sh` |
| P3 | `reseetz call` with no method (builds the capability table, lists it) | 2.71 ms | 600 (2.09–7.55 ms) | 2026-12-12 | `cloud-4b` | `scripts/cli-start.sh` |
| P4 | clap's share of P2: the first `Cli::try_parse_from` in a fresh process | 0.25 ms (repeated in one process: 80 µs, 5 runs of 2,000, 78–102 µs) | 200 (0.21–0.82 ms) | 2026-12-12 | `cloud-4b` | the `RESEETZ_CLAP_BENCH` snippet in [development.md](development.md#cli-cold-start), release build, then `for i in $(seq 200); do RESEETZ_CLAP_BENCH=1 target/release/reseetz; done` |

## Formal checks

The examples in [verification.md](verification.md), through `scripts/verify.sh`, timed with bash
`time` (real), 3 runs each, after Kani 0.68.0 and the pinned tla2tools.jar were installed. Load
average 1.1–2.7 during the runs.

| Row | Measure | Value | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- |
| V1 | TLC, `JobLease.cfg` (safety, 9,894 distinct states), JVM start included | 1.22 s | 3 (1.19–1.22 s) | 2026-12-12 | `cloud-4` | `time scripts/verify.sh tla` |
| V2 | TLC, all three `JobLease` configs, liveness included | 3.39 s | 3 (3.28–3.42 s) | 2026-12-12 | `cloud-4` | `time scripts/verify.sh tla-all` |
| V3 | loom, `reseetz_core::quota`'s 3 model tests: built · from an empty `target/loom` (crates downloaded) | 0.65 · 9.69 s | 3 each (0.63–1.04 · 9.56–9.78 s) | 2026-12-12 | `cloud-4` | `time scripts/verify.sh loom`; cold with `rm -rf target/loom` first |
| V4 | Kani, `reseetz-tunnel`'s harness: built · from an empty `target/kani` | 1.57 · 16.9 s | 3 each (1.51–1.69 · 16.6–17.2 s) | 2026-12-12 | `cloud-4` | `time scripts/verify.sh kani reseetz-tunnel`; cold with `rm -rf target/kani` first |

## Cargo and Bazel

The same work under both tools, from `tools/ci-spikes/scripts/bazel-bench.py`. Each cell is Cargo ·
Bazel, and the last seven rows are Bazel alone, which lints and tests in one command where Cargo
runs two. Memory is the peak of all the tool's processes, Bazel's background server included.
Written is what went to disk during the run. Cargo has CI's settings: not incremental, and the `ci`
profile for lint and tests.

- **From nothing:** no build state; dependencies and toolchains already downloaded.
- **New machine:** only what CI keeps from main. For Cargo, built dependencies; for Bazel, main's
  results in a cache on the same disk, so BuildBuddy's network time isn't in here.
- **Warm machine:** the one that just built main, with Bazel's server still running.

An edit changes a function body. The tests are the ones both tools run (`docs/bazel.md`).

Build state left on disk, Cargo · Bazel's output base + its shared cache: lint 185 · 711 + 670 MB,
tests 536 · 907 + 1,346 MB, release 386 · 613 + 678 MB.

| Row | Measure | Time | CPU time | Peak memory | Written | Runs (range) | Date | Machine | Command |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Z1 | Lint: from nothing | 13.4 · 29.5 s | 49.6 · 91.9 s | 739 · 1,269 MB | 202 · 659 MB | 3 each (9.5–15.3 · 29.3–44.3 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 lint` |
| Z2 | Lint: new machine, nothing changed | 1.6 · 5.7 s | 5.3 · 19.6 s | 349 · 671 MB | 4 · 2 MB | 3 each (1.4–3.6 · 5.2–10.1 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 lint` |
| Z3 | Lint: new machine, `reseetz` edited | 1.5 · 8.6 s | 5.0 · 27.0 s | 353 · 856 MB | 4 · 262 MB | 3 each (1.4–1.6 · 6.0–9.3 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 lint` |
| Z4 | Lint: new machine, `reseetz-core` edited | 1.9 · 8.8 s | 6.6 · 28.9 s | 338 · 1,002 MB | 4 · 351 MB | 3 each (1.6–2.4 · 7.9–17.2 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 lint` |
| Z5 | Lint: warm machine, nothing changed | 0.1 · 0.2 s | 0.1 · 0.4 s | 54 · 629 MB | 0 · 0 MB | 3 each (0.1–0.1 · 0.2–0.9 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 lint` |
| Z6 | Lint: warm machine, `reseetz` edited | 0.7 · 0.8 s | 1.3 · 1.8 s | 262 · 840 MB | 0 · 0 MB | 3 each (0.6–1.0 · 0.7–1.5 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 lint` |
| Z7 | Lint: warm machine, `reseetz-core` edited | 1.8 · 2.9 s | 5.5 · 8.2 s | 338 · 923 MB | 3 · 18 MB | 3 each (1.3–2.5 · 2.5–8.4 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 lint` |
| Z8 | Tests: from nothing | 21.8 · 27.1 s | 69.8 · 88.9 s | 1,577 · 1,330 MB | 553 · 870 MB | 3 each (21.3–21.8 · 24.3–27.1 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 test` |
| Z9 | Tests: new machine, nothing changed | 8.5 · 5.1 s | 21.4 · 17.6 s | 1,387 · 614 MB | 175 · 62 MB | 3 each (7.9–9.1 · 4.7–5.4 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 test` |
| Z10 | Tests: new machine, `reseetz` edited | 8.1 · 7.2 s | 22.7 · 21.6 s | 1,404 · 1,036 MB | 170 · 403 MB | 3 each (7.8–9.3 · 6.8–9.3 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 test` |
| Z11 | Tests: new machine, `reseetz-core` edited | 8.0 · 10.1 s | 21.4 · 33.5 s | 1,388 · 1,368 MB | 170 · 568 MB | 3 each (7.8–16.9 · 10.0–10.9 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 test` |
| Z12 | Tests: warm machine, nothing changed | 2.4 · 0.2 s | 1.3 · 0.5 s | 58 · 640 MB | 0 · 0 MB | 3 each (2.4–3.0 · 0.2–0.7 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 test` |
| Z13 | Tests: warm machine, `reseetz` edited | 4.8 · 2.2 s | 5.9 · 4.3 s | 736 · 967 MB | 38 · 53 MB | 3 each (4.7–5.5 · 2.0–3.3 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 test` |
| Z14 | Tests: warm machine, `reseetz-core` edited | 8.0 · 5.4 s | 19.3 · 16.0 s | 1,668 · 1,279 MB | 131 · 200 MB | 3 each (7.3–8.1 · 5.0–6.4 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 test` |
| Z15 | Release build of `reseetz`: from nothing | 33.3 · 47.2 s | 118.4 · 155.3 s | 834 · 1,325 MB | 403 · 567 MB | 3 each (33.2–34.0 · 43.8–49.1 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 release` |
| Z16 | Release build of `reseetz`: new machine, nothing changed | 11.2 · 4.9 s | 35.5 · 16.6 s | 558 · 583 MB | 27 · 16 MB | 3 each (10.3–11.3 · 4.7–5.7 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 release` |
| Z17 | Release build of `reseetz`: new machine, `reseetz` edited | 11.4 · 13.2 s | 35.8 · 44.0 s | 573 · 1,100 MB | 27 · 246 MB | 3 each (10.7–11.5 · 11.2–14.8 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 release` |
| Z18 | Release build of `reseetz`: new machine, `reseetz-core` edited | 12.0 · 16.8 s | 38.3 · 53.5 s | 560 · 1,150 MB | 27 · 277 MB | 3 each (11.2–14.2 · 14.8–20.6 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 release` |
| Z19 | Release build of `reseetz`: warm machine, nothing changed | 0.1 · 0.2 s | 0.1 · 0.4 s | 44 · 632 MB | 0 · 0 MB | 3 each (0.1–0.1 · 0.2–0.7 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 release` |
| Z20 | Release build of `reseetz`: warm machine, `reseetz` edited | 9.1 · 8.1 s | 27.8 · 25.6 s | 572 · 1,143 MB | 18 · 20 MB | 3 each (7.2–12.3 · 6.8–10.7 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 release` |
| Z21 | Release build of `reseetz`: warm machine, `reseetz-core` edited | 11.2 · 11.3 s | 34.4 · 34.8 s | 559 · 1,135 MB | 25 · 23 MB | 3 each (10.2–12.7 · 10.3–17.4 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 release` |
| Z22 | Lint and tests in one Bazel command: from nothing | 31.5 s | 103.3 s | 1,278 MB | 902 MB | 3 each (30.2–31.9 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 both` |
| Z23 | Lint and tests in one Bazel command: new machine, nothing changed | 5.7 s | 19.6 s | 710 MB | 62 MB | 3 each (5.5–5.7 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 both` |
| Z24 | Lint and tests in one Bazel command: new machine, `reseetz` edited | 8.0 s | 25.9 s | 1,103 MB | 425 MB | 3 each (7.7–8.1 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 both` |
| Z25 | Lint and tests in one Bazel command: new machine, `reseetz-core` edited | 11.6 s | 40.6 s | 1,331 MB | 602 MB | 3 each (11.4–12.2 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 both` |
| Z26 | Lint and tests in one Bazel command: warm machine, nothing changed | 0.2 s | 0.4 s | 656 MB | 2 MB | 3 each (0.2–1.1 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 both` |
| Z27 | Lint and tests in one Bazel command: warm machine, `reseetz` edited | 2.3 s | 5.8 s | 1,079 MB | 58 MB | 3 each (2.3–2.4 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 both` |
| Z28 | Lint and tests in one Bazel command: warm machine, `reseetz-core` edited | 6.4 s | 21.2 s | 1,371 MB | 210 MB | 3 each (6.3–6.6 s) | 2026-12-12 | `vm-4` | `bazel-bench.py --rounds 3 both` |

## Not yet measured

Claims with no number yet are listed in [benchmarks-pending.md](benchmarks-pending.md), a file of
independent bullets that merges without conflicts.
