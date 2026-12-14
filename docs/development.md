# Development

The everyday commands are in the [README](../README.md#the-fast-loop) and
[AGENTS.md](../AGENTS.md#build--validate). This page covers setups beyond one checkout.

## Working in several worktrees

People and coding agents often work several branches at once, one git worktree each. Every
worktree builds into its own `target/`, so disk use and cold builds grow with the number of
worktrees, and parallel `cargo` runs compete for the same cores.

### What one worktree costs

Measured in a fresh worktree, each step adding to the last ([Sizes](benchmarks.md#sizes)):

| After | Root `target/` | Of which `incremental/` | Row |
| --- | --- | --- | --- |
| `cargo c` | 256 MB | 81 MB | [S2](benchmarks.md#sizes) |
| `cargo t` (test binaries built) | 1.19 GB | 470 MB | [S3](benchmarks.md#sizes) |
| `cargo build --release -p reseetz` | 1.71 GB | 609 MB | [S4](benchmarks.md#sizes) |

The desktop workspace builds into its own `desktop/target/`: 626 MB after
`cd desktop && cargo check --all-targets` ([S5](benchmarks.md#sizes)). A worktree that has run
the root tests, a release build and a desktop check holds 2.33 GB of build output (S4 + S5), none
of it shared with another worktree.

The `dev` profile already keeps this down: `debug = "line-tables-only"` for our crates and no
debuginfo for dependencies (`Cargo.toml`, `[profile.dev]`). Keep those settings when you tune the
profile; full debuginfo would grow every worktree.

### Recommended setup

1. **One worktree per branch, one `target/` per worktree.** Create them with
   `make worktree NAME=<branch>`. It branches from `origin/main` (set `BASE` to change that), puts
   the worktree under `../reseetz.worktrees/` (set `RESEETZ_WORKTREES` to change that), and prints
   the hints below that apply to your machine.
2. **Share registry dependencies with sccache.** `make tools`, then
   `export RUSTC_WRAPPER=sccache`. A new worktree then gets most dependencies from the cache
   instead of compiling them. sccache keys on absolute paths and can't cache incremental units, so
   it does not help our own crates; dependencies are most of a cold build anyway. (How much it
   saves is [not yet measured](benchmarks.md#not-yet-measured).)
3. **Reuse a finished worktree instead of creating one.** When a branch is merged,
   `make worktree NAME=<next-branch> REUSE=<finished>` checks the next branch out from `origin/main`
   in the same directory. Its warm `target/` stays, so the next build is incremental instead of
   cold. The worktree keeps its old directory name; it is not moved (see "Baked paths" below).
4. **Run few whole-workspace gates at once.** Each `make ci` or `cargo t` uses every core. Several
   at once overload the host and make test timeouts fire. Serialize them, for example with
   `flock /tmp/reseetz-gates.lock make ci`, or set `CARGO_BUILD_JOBS` lower in each worktree.
5. **Prune what grows.** `incremental/` is the largest part that a later build can do without:
   `rm -rf target/*/incremental` in a worktree you are not actively editing. On long-lived
   worktrees, `cargo sweep --time 7` (`cargo binstall cargo-sweep`) removes artifacts unused for a
   week, and `cargo clean -p <crate>` drops one crate's.
6. **macOS: keep Spotlight out of build output.** Spotlight indexes every file a build writes. Add
   the worktree directory to System Settings › Spotlight › Search Privacy before running many
   worktrees.

### What not to do

- **No shared `CARGO_TARGET_DIR` across worktrees.** Cargo locks the whole target directory, so
  parallel builds wait on each other. Workspace crates from two worktrees get the same metadata
  hash and overwrite each other. `cargo clean` in one worktree wipes them all.
- **Don't hard-link one `target/` into another.** Cargo rewrites some files in place, so a build
  in one worktree changes the other's.
- **Seeding a new `target/` from another worktree's** (copying or cloning it) only saves work for
  units cargo still considers fresh, and those carry the paths of the checkout that built them;
  see below.

### Baked paths

A binary that captures a path at compile time, with `env!("CARGO_MANIFEST_DIR")`, `file!()` or an
`OUT_DIR` path, keeps pointing at the checkout that built it. When a `target/` is reused in another
directory, a test or tool that cargo considers fresh then reads the other checkout's files: it can
pass on files your branch changed, and CI, which builds from scratch, disagrees.

So code that reads repository files resolves the path at run time:
`std::env::var_os("CARGO_MANIFEST_DIR")`, which cargo and nextest set for test processes and
`cargo run`, and cargo sets for build scripts. The `baked-manifest-dir` rule in `repo-rules.toml`
(CI's `static` job) fails on any `env!("CARGO_MANIFEST_DIR")`. If you do move a worktree, run
`cargo clean -p <crate>` for any crate whose build output still records a path.

## MSRV

The minimum supported Rust version follows the pinned toolchain: `rust-version` in `Cargo.toml`
is `rust-toolchain.toml`'s `channel` without the patch, and `clippy.toml`'s `msrv` matches it
(the `msrv` rule in `repo-rules.toml`, which CI's `static` job checks). Resolver 3 picks
dependency versions compatible with `rust-version`, so a wrong value silently changes resolution.

Bump them together, with Rune's toolchain (`desktop/`). Dependabot's `rust-toolchain` PR is the
prompt to do that, not something to merge alone.

A library crate meant for crates.io may declare an older `rust-version`. It then needs a CI job
that installs that toolchain and runs `cargo check -p <crate> --all-targets`, so the claim is
tested.

## Lints

`[workspace.lints]` in `Cargo.toml` is the baseline: clippy `pedantic` at warn, with the noisy
lints allowed by name, and `allow_attributes_without_reason` denied. Silence a lint at the site
with `#[expect(lint, reason = "...")]`, which also warns once the suppression is no longer needed.
`clippy.toml` holds thresholds and `disallowed-methods`: `std::thread::sleep`, `tokio::time::sleep` and
`Command::new` need a reasoned `expect`, because fixed sleeps and per-call spawns are where latency
hides without showing up in a CPU profile. Wait on the event, pace timed loops against deadlines
(`next = start + i * period`), and keep one long-lived child rather than spawning per call.
`Instant::now` and `SystemTime::now` need one too: read an injected `Clock`, so a test can move the time.

A template update brings `clippy.toml`, but not the code in `apps/` and `crates/`. When it bans a method,
`cargo lint` names your calls: change each to what the message says, or give it an `expect` with a reason.
Rustdoc lints deny broken and private intra-doc links; CI builds the docs with `-D warnings`.

## Tests on a loaded host

Unit tests use the fake `Clock` and `Sleeper` and never wait. Tests that need real threads,
processes or sockets run on shared CI runners and on laptops building several worktrees, so:

- Assert on absolute wall time only when timing is the feature.
- Wait on the event or the resource (a line logged, bytes received, a port accepting, CPU used),
  with a wall-clock cap only as the timeout.
- Bound durations relative to each other, not to a constant.
- When a timing test fails only under load, first ask whether the code assumes prompt scheduling.
  It is often a real bug (work scheduled from a fixed offset bunches up after a late wake-up), and
  loosening the bound would hide it.

`make stress` (`scripts/stress.sh`) runs the suite under a CPU and fork burner, so load-only
failures show up on purpose (docs/timing-tests.md). CI does not retry a failed test; should a
retry ever be configured, `scripts/ci/flaky.sh` lists every test that passed only on retry as a
warning on the PR and in the job summary. A heavy test joins a nextest test group (`.config/nextest.toml`)
with a reason; a slow test gets an override with a reason, never a global timeout bump.

### Which test runner

Use `cargo t` (nextest) in the inner loop as well as in CI. On this suite it is the faster runner,
quiet or loaded: 5.6 s against 6.7 s for `cargo test --workspace` on a quiet 4-CPU VM
([B10](benchmarks.md#build-loop)), 17.8 s against 19.5 s under a CPU and fork burner
([B11](benchmarks.md#build-loop)). libtest spends less CPU (no process per test), but it runs one
binary after another, so each binary's few multi-second socket and process tests wait in line.
nextest at 2× cores threads was faster still (5.2 s and 14.7 s), since many tests wait on sockets
and child processes; `--test-threads 8` is yours to pass, not a default, until other hosts are
measured.

A workspace of hundreds of sub-millisecond tests can turn this around, since there the process per
test dominates (reported in #147, not measured here: [pending](benchmarks-pending.md)). Re-run
B10's command before switching runners, here or in a repository made from this template.

`cargo test` stays the tool for what needs one process: `make props`, the first pass of
`make stress`, and the scheduled `properties` and `i686` workflows. Two things to know when you
read its results:

- **A test that fails under `cargo test` and passes under nextest** usually shares process-wide
  state with another test in its binary: a `static`, an environment variable, the current
  directory. nextest's process per test hides that, and pull requests run only nextest, so the
  first sign is often a scheduled libtest run after the merge. Treat it as a bug in the test or
  the code, not as a flake.
- **A SLOW report on a loaded host** is often process start and scheduling, not the test. Re-run
  the test alone (`cargo nextest run -E 'test(=<name>)'`) before adding a timeout override or a
  test group.


## Property and model tests

Code whose correctness is a rule over every input, or over every sequence of actions, gets a
[tear](https://github.com/anomalyco/tear) test (`tear-pbt`, a dev-dependency) next to its unit
tests, in a `props` (properties) or `model` (action sequences) module:

- **Properties**: parsers and codecs round-trip and never panic on garbage
  (`reseetz-tunnel` `target`, `reseetz-core` `paginator`), a rule agrees with a naive reference
  (`reseetz-tunnel` `allow`), a computation is total over its whole input range (`retry`), a token
  verifies and rejects any one-byte change (`reseetz-tokens`).
- **Model tests**: a generated sequence of actions and fake-clock jumps against the real type,
  checking after every step only the facts the type exposes, never a shadow re-implementation
  (`circuitbreaker`, `ratelimit`). Bias the action generator toward edges: bursts, cancels
  mid-flight, exact boundaries, huge clock jumps, values past configured maxima. Use `.cover()` so
  a test fails if the generator never reaches the case it exists for.

Time comes only from `reseetz_core::clock::Fake`; no real sleeps. A failure prints the shrunk
counterexample and a replay line:

```bash
PBT_REPLAY=tpbt2_... cargo test -p reseetz-core circuitbreaker::tests::model
```

PR CI runs them at a fixed seed (`PBT_SEED` in `ci.yml`). The nightly `Properties` workflow and
`make props` run 50,000 cases per property at a random seed. A model over real sockets (the tunnel's
`sockets` module: an HTTP/2 tunnel and a counting echo upstream) costs tens of milliseconds a case,
so it is named outside the `props`/`model` filter and runs at 1,000. A bug they find gets a named minimal
regression test beside the fix (see `a_cancelled_probe_frees_the_slot`). Local failures are saved
in `.tear-failures/` (ignored by git) and replayed first on the next run.

Past what a test can reach, [verification.md](verification.md) places the formal checks: TLA+
for a design with crash exits, loom for a lock-free protocol, Kani for arithmetic on untrusted
input.

## AGENTS.md

Every coding agent reads AGENTS.md on every turn (CLAUDE.md includes it), so each byte costs
tokens all session, and its long multi-item lines were the most conflicted file in parallel work.
It keeps a fixed skeleton, in order: Working rules, Layout, Benchmarks and public docs, CI, Build &
validate, Unsafe boundaries, Map. The e2e test `agents_md_keeps_its_sections_and_size_budget`
holds the rules to 9,000 bytes and the Map to 3,000 (one line per crate). A rule that needs more
than a few lines links to a doc here instead; the budget doesn't rise.

## Where an operation's time goes

A wall time says that an operation is slow, not why. Before optimizing one, split its time into
categories against production-sized state. A lookup that is O(inventory) costs nothing on a
developer machine with five users and dominates in production.

```bash
scripts/profile-op.sh -u 50000 healthz users-page users-deep users-create
scripts/profile-op.sh -u 500000 -t 5 users-deep     # -t: the 5 frames behind each category
```

For each operation the script:

1. Builds the release `reseetz`. perf names frames from its symbols; the release profile strips line
   tables (`strip = "debuginfo"`), so a frame is a function, not a line.
2. Starts one `reseetz serve` and seeds it with `-u` users. This is the large-state fixture.
3. Makes 1 warm-up call and `-n` timed calls (default 200) over one keep-alive connection from a
   Python client, and prints the median, the p90 and the load average. The client's own time is in
   these numbers, and the same for every operation. For the server alone, use `reseetz loadgen` (rows R1–R3).
4. Runs the operation back to back while `perf record` samples the server for `-s` seconds
   (default 2), with DWARF call stacks.
5. Gives each sample the category of the nearest frame, from the leaf up, that has one.

Operations live in `scripts/profile/drive.py`. Categories live in `scripts/profile/categories.tsv`,
one regex on the frame's crate per line, first match wins; add a line when a new crate shows up as
`other`. A frame with no category, such as `memcpy`, passes the sample to its caller, so a copy
counts towards whoever asked for it.

What it can't see:

- perf samples on-CPU time only. Idle threads don't count, and neither do threads blocked on another
  thread. Time spent asleep or waiting for a subprocess doesn't show either: if the median is far
  above the CPU the samples account for, look for waits.
- `users-page` is served from the users cache after its first call (30 s TTL). A tight loop of one
  URL measures the cache. `users-deep` uses a different cursor on every call, so every call misses
  and reaches the store. There are only `-u`/2 cursors, though: with a small `-u` or a long `-s`
  the loop reuses them and hits the cache, and the script warns when it does.
- `users-deep`'s timed calls page from the end of the list, but its profiling loop starts about
  three quarters of the way in, past the cursors the timed calls used. A cost that grows with depth
  is a little smaller in the profile than in the timing: the "before" store shares in O3 and O5
  understate it.
- A failed `perf record` stops the script with perf's message. The usual cause is
  `perf_event_paranoid` above 2.

It needs Linux, `perf` and `perf_event_paranoid` ≤ 2. On Ubuntu, install `linux-tools-generic`.
On a cloud VM, `/usr/bin/perf` refuses the kernel; the script then uses the versioned binary under
`/usr/lib/linux-tools`. On macOS, `sample <pid> 2` gives the same stacks, but the categorizer reads
`perf script` output only.

### What it found

At 50,000 users, the store's share of a deep page was 26%
([O3](benchmarks.md#where-an-operations-time-goes)). At 500,000 it was 80%, and the page took
0.92 ms ([O5](benchmarks.md#where-an-operations-time-goes)). `MemoryStore::list` scanned from the
first user to the cursor. Ids only ascend, so it now binary-searches for the cursor:
a deep page at 500,000 users now takes 0.127 ms, with the store at 3% of it
([O6, O7](benchmarks.md#where-an-operations-time-goes)). Everywhere else, the kernel's network
syscalls take the largest share, 55–63%, because one request per round trip is mostly I/O. The
routing and middleware stack (axum, tower-http's trace, request-id, timeout and compression
layers) comes next at 12–17%, ahead of hyper itself.

## Which crate gates the build

As a workspace grows, one shared crate tends to absorb everything. Its compile then sits on every
build's critical path, and any edit to it rebuilds every dependent. Look before splitting
anything: the crate that gates the build is often not the one you'd guess.

### Measuring

```bash
cargo clean -p <each workspace crate> --profile ci   # what CI's cache restores: deps built, ours not
cargo test --no-run --locked --profile ci --workspace --timings
```

Open `target/cargo-timings/cargo-timing.html`. In the unit graph, find units that **start late
and end last**: everything after them waits. Also find units that **many others wait on**: in the
table, a unit whose end time is the start time of several others. `UNIT_DATA` in the same file has
each unit's start and duration if you'd rather script it.

To compare a change, use the method from #31:

- a fresh `CARGO_TARGET_DIR` per variant;
- a warm-up run before timing incremental builds;
- variants alternated, with medians of at least 3 runs;
- the host's load recorded.

Put the result in [benchmarks.md](benchmarks.md).

### What it shows here

- **Cold:** `rustls` (opt-level 2 in dev) and `ring`'s build script bound the build. No workspace
  crate starts before 12 s ([L8](benchmarks.md#ci-work-locally)).
- **Warm:** with dependencies cached, as in CI, the build closes with the `reseetz` app's three large
  targets: the bin, its unit tests and `e2e`, about 4 s each, in parallel
  ([L7](benchmarks.md#ci-work-locally)). `reseetz-core` takes under a second.

So today the bottleneck is the app crate, not `reseetz-core`.

### Keeping `reseetz-core` splittable

`reseetz-core` stays cheap to split only while its top-level modules form a DAG. If `a` names
`crate::b` and `b` names `crate::a`, neither can move to its own crate until the cycle is broken,
and a cycle held together by a few shared types grows quickly. The unit test
`module_graph::top_level_modules_have_no_cycles` in `crates/reseetz-core/src/lib.rs` fails when one
forms. It reads any `crate::name` or `super::name` text (and each item of a `crate::{...}` group),
comments included, so a stale path in a comment counts too. It misses a module used only through a
re-export in `lib.rs`. To break a cycle, move the shared types it needs into a small leaf module
(later a leaf crate), so both sides depend on that instead of on each other.

To split a large crate:

1. Find the cycles (strongly connected components) and break them.
2. Move shared types to a leaf.
3. Split the rest into crates that can build in parallel.

## CLI cold start

A CLI that an agent or script runs thousands of times pays process start-up on every call. Clap
builds its whole command tree before any command runs, so with many subcommands that can be a large
share of a short command. Measure before cutting it.

### Measuring

1. Compare `--version` against the process floor: `scripts/cli-start.sh` times `/bin/true`,
   `reseetz --version`, a short command and `reseetz call` as fresh processes (hyperfine `-N`, so no shell
   start-up is counted), and prints each median with its distance from the floor.
2. Time clap on its own. Without `perf`, paste this at the top of `main` in `apps/reseetz/src/main.rs`
   for one release build, and don't commit it:

   ```rust
   if let Ok(n) = std::env::var("RESEETZ_CLAP_BENCH") {
       let n: u32 = n.parse()?;
       let t = std::time::Instant::now();
       for _ in 0..n {
           std::hint::black_box(Cli::try_parse_from(["reseetz", "token", "issue", "--sub", "bench"]).ok());
       }
       println!("{:?}", t.elapsed() / n);
       return Ok(());
   }
   ```

   `RESEETZ_CLAP_BENCH=1` gives the first parse in a fresh process, which is what each call pays (page
   faults included). A large `n` gives the steady-state cost, which is much lower and not what a
   one-shot process sees.

### Deciding

If clap's first parse is more than about a fifth of a hot command, consider a hand-written fast
path for that command. Otherwise don't.

Today it isn't: clap's first parse is 0.25 ms of `reseetz token issue`'s 2.06 ms, about 12%
([P4, P2](benchmarks.md#cli-start-up)). The process floor alone is 1.13 ms
([P1](benchmarks.md#cli-start-up)). `reseetz`'s agent front, `reseetz mcp`, is one long-lived process, so it
pays start-up once rather than per call.

If a fast path is ever added, keep it from drifting from the clap definition:

- It builds the same `Cli` struct. Anything it doesn't recognize (any flag, a wrong count, a parse
  failure) returns `None` and falls back to `Cli::parse_from`, so help and errors stay clap's.
- A test walks `Cli::command().get_arguments()` for each subcommand the fast path accepts. It
  compares id, long and short names, aliases, `env`, defaults, `num_args`, action and position with
  a table the fast path declares, so an `env =` or default added in clap fails the test rather than
  being ignored.
- A test parses each accepted form both ways and compares every field.
- Add a before/after row from `scripts/cli-start.sh`.

## Cloud agents and fresh VMs

A fresh VM, container or cloud agent starts with no Rust toolchain. `scripts/cloud-env-setup.sh`
installs everything a session needs, and the versions match CI's:

- the system libraries: a C compiler for ring, `git`, `curl`, and `--desktop` adds Rune's
  Wayland libraries;
- the toolchain from `rust-toolchain.toml`;
- every tool in `ci/tools.txt`, the file CI's install steps read:
  - nextest, deny, llvm-cov, typos, zizmor and the rest, through `cargo binstall`;
  - shellcheck, bun and cargo-binstall itself, as release tarballs checked against
    `ci/tools.sha256`;
  - actionlint, the same way, through the script CI uses (`scripts/ci/actionlint.sh`).

It then warms the caches with `cargo fetch`, `cargo check --all-targets` and
`cargo nextest run --no-run`, so the first `cargo c` and `cargo t` don't start cold.

```bash
scripts/cloud-env-setup.sh            # everything, then warm the caches
scripts/cloud-env-setup.sh --plan     # what it would install, at which versions
scripts/cloud-env-setup.sh --no-warm  # tools only
```

It's safe to re-run: a tool already at its pinned version is skipped. A step that fails, such as
an unreachable host, prints a warning, and the rest still run. The summary names what failed,
and the script exits 0 so that a setup hook still boots; `--strict` exits 1 instead.

- **Cloud agents.** Paste `scripts/cloud-env-setup.sh` into the environment's setup script. It
  runs from the checkout's root. You can also build a VM snapshot after one run, so later
  sessions start warm.
- **Codespaces and VS Code.** `.devcontainer/devcontainer.json` runs the same script on create.
- **Bumping a tool.** Change its line in `ci/tools.txt`. For a tool the script downloads as a
  tarball (cargo-binstall, shellcheck, bun), also add the new tarball's SHA-256 to
  `ci/tools.sha256`, for both x86_64 and aarch64; actionlint needs all four platforms. Bun's release publishes its sums in
  `SHASUMS256.txt`. `scripts/ci/repo-rules.sh origin/main` (CI's `static` job) fails when a hash
  is missing, or when the workflows' `BUN_VERSION` differs from `ci/tools.txt`.

## Small VMs: low-disk mode

A small VM or cloud agent (4 vCPU, 4 GiB of RAM, 10 GB of disk) can run out of disk or memory
under the default `dev` profile: incremental output is 470 MB of the 1.19 GB a test build leaves
in `target/` ([S3](benchmarks.md#sizes)), and every parallel rustc or linker takes its own
memory. Low-disk mode builds without incremental output or debuginfo, runs fewer jobs, and checks
free disk before a build starts. After every gate, `target/` holds 629 MB in the mode
([S6](benchmarks.md#sizes)). In a 4 GiB, 4 CPU, 10 GB box, `scripts/check.sh` passes from a
fresh clone with no manual cleanup, peaking at 1.77 GB of memory and using 1.03 GB of disk
([S7](benchmarks.md#sizes)).

Switch it on with `RESEETZ_LOW_DISK=1`. Without the variable, `scripts/low-disk.sh` switches it on by
itself when the disk holding `target/` has less than 20 GB free (`RESEETZ_LOW_DISK_FREE_GB`) or the
host has less than 8 GB of RAM (`RESEETZ_LOW_DISK_RAM_GB`); `RESEETZ_LOW_DISK=0` keeps it off. In a
container, RAM is its cgroup's memory limit when that is lower than the host's. In the mode:

- `CARGO_INCREMENTAL=0` and `CARGO_PROFILE_DEV_DEBUG=0`: no `incremental/` and no debuginfo;
- `CARGO_BUILD_JOBS`: one job per 1.5 GiB of RAM, at most the CPU count (2 on a 4 GiB VM); a
  value you set wins;
- before building, `target/*/incremental` and the output of other target triples (what
  `scripts/cross-clippy.sh` leaves) are deleted; other directories, such as `cargo llvm-cov`'s
  `target/llvm-cov-target`, are kept;
- a preflight fails with "N GB free, need M" before a build instead of an ENOSPC mid-link. It
  needs 3 GB in the mode and 6 GB otherwise; set `RESEETZ_MIN_FREE_GB` to change that.

```bash
scripts/check.sh                       # fmt check, clippy, deny, tests, in the mode when it applies
scripts/check.sh --no-test             # without the tests
scripts/low-disk.sh status             # whether the mode is on, and why
eval "$(scripts/low-disk.sh env)"      # the mode's variables in this shell, for plain cargo
scripts/low-disk.sh preflight [GB]     # just the free-disk check
scripts/low-disk.sh prune              # just the pruning
```

`scripts/cloud-env-setup.sh` switches the mode on for the VM it sets up when it applies: it
exports `RESEETZ_LOW_DISK=1` from `~/.profile` and `~/.bashrc`, and writes the settings to
`$CARGO_HOME/config.toml`, so a plain `cargo t` in a later session gets them too (it leaves a
config file it didn't write alone and prints the lines to add). Incremental builds are what make
an edit-rebuild loop fast, so on a machine with room, leave the mode off.
