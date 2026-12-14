# CI

How CI is laid out, what a red main means and how to forward-fix it.

## The model

- **Pull requests** get fast feedback. A PR's newer push cancels its older run. Each Rust job
  decides as its first step whether the PR touched anything Rust can see
  (`scripts/ci/changes.sh`, from the path rules in `ci/paths.txt`, which `reseetz-classify` and
  `scripts/prepush.sh` read too); a docs- or web-only PR skips the steps, and the job still reports
  success, so required checks stay green. So does a PR of only workflows and scripts that no Rust
  job runs and no test reads; `static` still lints those and runs the scripts' tests. The decision is a step, not a separate `changes` job: a
  `needs:` would put a whole job in front of `test`, the critical path. The same step gates the
  formal checks (TLC in `static`, loom in `cross`) on their own files
  ([verification.md](verification.md#placement)), and `test` runs the e2e release-script tests
  (`changelog_*`, `first_publish_*`, `publish_*`, `release_*`, `set_version_*`) only when their
  inputs change: the release scripts, the manifests, the e2e tests and their support, and the files
  `test` runs them with (`scripts/leak-check.sh`, `scripts/ci/recover.sh`, `ci/tools.txt`) (benchmarks L18).
  The release tests copy the scripts into a throwaway workspace, so the changelog is not an input.
  A test takes one of those names only if it runs a release script (an e2e test checks it).
  `crates/reseetz-classify` holds the same rules in
  Rust (a test fails when the two disagree on any tracked path) and audits the files code reads
  from the checkout: a test that reads a path whose change would skip the Rust jobs fails
  (`reseetz-classify audit`), and so does a script that `lint`, `cross` or `test` runs
  (`rust_jobs_scripts_are_rust`). Reads it can't see in the source, through a variable, are declared in
  `ci/runtime-reads.txt`. On main, the `Reads` workflow runs the tests under strace and fails on
  each path a test read that the scan and the declarations miss (`reseetz-classify trace`).
- **Left to main**: a pull request gets `static`, `lint`, `cross` and `test`
  (Linux, default features). These run after the merge instead, and what they catch is fixed forward:
  - `features`: every feature combination
  - `integration`: every supported Postgres major, and Valkey
  - `coverage`
  - `build`: the release binary
  - Kani (in `lint`), for the crates the last commit changed
  - the macOS and Windows tests (`hosts.yml`)
  - the browser tests, and that the generated TypeScript types match (`e2e` in `web.yml`) <!-- strip:web -->

  A change aimed at one of these can ask for it before merging:
  `scripts/ci/dispatch.sh ci integration <branch>`. For Kani that is `ci lint <branch>`, which runs
  every harness (at a commit from before 2026-12-13 it runs none).
- **Bazel**: the `bazel` workflow runs tests and clippy on grotz as a second, optional check ([bazel.md](bazel.md)). <!-- strip:bazel -->
- **Attestations**: a PR whose head the pre-push gate signed (`scripts/prepush.sh --attest`) gets an
  `attest` job that verifies the signature. For now it only reports; no job is skipped on its account
  ([attest.md](attest.md)).
- **Main** is checked after the merge, and runs are **coalesced**. Every push to main joins one
  concurrency group that never cancels a running run. While a run is going, the next push waits;
  a newer push replaces the waiting one. So one run covers every merge since the last finished
  run, CI never falls behind, and no run is wasted on a commit that's already been superseded.
- **`static`** is every check that builds nothing: formatting, `unsafe`, the written rules, workflows,
  shell scripts and their tests, spelling, links, `cargo deny` and `cargo shear`. They run at the same
  time on one runner (`scripts/ci/together.sh`), each with its own output and its own error, and all
  of them finish even when one fails. They share a job because every job waits for a runner: a pull
  request uses five (`static`, `lint`, `cross`, `test`, `ci`).
- **`cross`** lints the macOS and Windows code and runs the loom tests. `lint` and `test` decide when a
  pull request is done, so what needs neither's build runs beside them
  ([C28](benchmarks.md#ci-wall-time)).
- **`semver`** gets a runner only once a crate has a release. `static` looks that up, so from then on
  `semver` starts when `static` is done.
- **The `ci` job** of `ci.yml` is the one check to require. It is red if any job failed or was
  cancelled, or if a dispatch ran no job at all (a misspelled name, or `semver`, which only runs on
  pull requests); green if the rest passed or were skipped. On main it also writes the coalesced
  range to the run summary: which merges this run covers, what the previous verdict was, and, when
  main just turned red, the commands to bisect it. On a pull request it says, for each failed job,
  whether main was red the same way ([My PR is red](#my-pr-is-red-is-it-me)).
- **Merge queue**: `ci.yml` also runs on `merge_group`, like a push to main (never cancelled,
  every job but `semver` and Kani). To turn it on in a derived repository: Settings → Rules → Rulesets → the default
  branch → "Require merge queue", and require the `ci` check.

### Time to green

`scripts/ci/pr-wall-time.py` reports how long pull requests take to turn green, from the jobs API:
the wall time from the first job's creation to the `ci` job finishing, the job that finished last
(the one worth shortening, often not the longest), and each job's queue wait and run time. It
needs `gh` signed in and uses only the standard library.

```bash
python3 -I scripts/ci/pr-wall-time.py                 # the last 20 successful pull request runs
python3 -I scripts/ci/pr-wall-time.py 226 231         # the runs of those pull requests
python3 -I scripts/ci/pr-wall-time.py --since 2026-12-10 --json
```

"Since run" counts from the run's own creation, so a run held behind a canceled one shows the wait
the first column hides. Run it before and after a change to compare medians; its test
(`scripts/ci/pr-wall-time.test.sh`) uses saved answers and never calls GitHub.

## Main is red: forward-fix

1. Open the red run's summary. It lists the merges since the last finished run and which jobs
   failed.
2. Find the first bad commit by running only the failed job at a commit in that range:

   ```bash
   scripts/ci/dispatch.sh ci test <sha>
   ```

   `scripts/ci/dispatch.sh <workflow> <jobs> [ref]` runs any job of `ci`, `web`, `miri`, `hosts`, `reads`,
   `template` or `strip` alone, at any branch, tag or commit, without a push. It sends a `repository_dispatch` event, which
   needs only Contents write (what a cloud agent session has); the same inputs (`jobs`, `ref`) are
   on each workflow's "Run workflow" button for `workflow_dispatch`. Dispatched runs get their own
   concurrency group, so they never delay or displace main's run, and they don't save caches.
   A dispatch runs main's workflow file on the ref's tree, so at a commit older than a script or
   action that file uses (`.github/actions/toolchain`, say), the job fails at that step. For
   those commits, push a branch at the commit and run the workflow on that branch with
   `workflow_dispatch` (the "Run workflow" button, that branch selected): its run uses the branch's
   own workflow file. That takes Actions write, which a cloud agent session doesn't have.
3. Fix forward on a branch. If the failed job is one that pull requests skip, run it on the branch
   before merging: `scripts/ci/dispatch.sh ci coverage <branch>`.

### Why main is red: the explain-red issue

Steps 1 and 2 usually run by themselves. When CI, Web, Hosts, Template or Strip fails on a push to
main, the `explain-red` workflow runs `scripts/ci/explain-red.sh` on the red run and keeps one open
issue, labeled `main-red-explained`, with what it found:

- **The last green commit, again.** It runs the failed check (only the failed tests, for a `test`
  job) on the last commit where the same workflow passed. If it fails there too (for tests: the
  same tests fail), something outside the repository changed (a new advisory, a tool, the runner),
  and it stops there. If it can't run there (exit 126 or 127, a crate cargo doesn't find, a build
  that fails before any test runs: the check came in since), it counts as passing.
- **The red commit, again.** If the check passes there, the failure doesn't reproduce: a flaky test,
  not a merge.
- **The first failing merge.** Otherwise it bisects the merges between, in one work tree with one
  build folder.
- **Why the pull request was green.** Its checks never ran that workflow (`Hosts` runs only on
  main), or skipped that job, or passed on an older main. In that last case it lists the merges the
  run never saw, and names the one that last changed the line the failure points at.

It reruns only the jobs it can run as CI does: `REPLAYABLE` in the script lists them (`static` and
`test` of CI), with the environment it copies from the workflow file at the red commit (`test`'s
`PBT_SEED`). Any other job, such as `integration` (Postgres and Valkey services, features), a job for
another host (the Windows and macOS jobs of `Hosts`), or a listed job whose workflow now sets
something the script doesn't know, is marked "Inferred, not rerun": the script names the only merge
in the range, or the one that added the failed test, and says it inferred that. So it never calls a
failure it couldn't rerun flaky. A check it has no command for is reported the same way.

Only a run of a push to this repository's main is explained, at a commit on main: the script
refuses any other run (a pull request's, a fork's), since it runs the commit's code. The job that
runs it reads only, and the checks run without the token. A second job,
`scripts/ci/explain-red-issue.sh`, posts the report as the issue's body, and as a comment when its
verdict is new (in a comment by the bot; a marker anyone else pastes doesn't count), and posts
nothing when a newer run of that workflow has finished on main since. If explain-red itself fails, the issue says so, with a link to its run. Which
workflows are red is read from their latest runs on main each time, not from the issue, so jobs of
different workflows need no lock; the issue closes once none is red. "Run workflow" on
`explain-red` (on main) explains one run by its id. Locally, in a clone with main's history:

```bash
REPO=owner/name EXPLAIN_RED_DIR=../explain-red scripts/ci/explain-red.sh <run-id>
```

`EXPLAIN_RED_DIR` keeps its work tree and build for the next run. The tests,
`scripts/ci/explain-red.test.sh` and `scripts/ci/explain-red-issue.test.sh`, use a throwaway
repository, saved API answers, stand-in checks and a fake `gh` that keeps issues in a folder.

Job ids: `ci`: `static`, `lint`, `cross`, `features`, `test`, `integration`, `coverage`,
`build`. `web`: `web`, `e2e`. `miri`: `miri`. `hosts`: `macos`, `windows`. `reads`: `reads`.
`template`: `template`. `strip`: `strip`. Several at once: `static,lint`; everything: `all`.

The `Hosts` workflow runs the tests on macOS and Windows (CI runs them on Linux and only lints the
other hosts' `cfg` arms). It isn't part of the `ci` check: a host-only failure is fixed forward.
The `Template` workflow checks that `scripts/template/init.py` still renames the whole tree
([docs/template.md](template.md)); also outside `ci`, also fixed forward.

The `Reads` workflow runs the tests under strace after each merge and writes to its run summary
every repository path a test opened, stat'ed or ran that a change could skip (`skippable`: the
reader passes on a pull request and main breaks later) or that nothing declares (`undeclared`:
safe under today's rules, but missing from the job's input set). Fix a finding by reading the
path through `repo_file`, or by declaring it in `ci/runtime-reads.txt`; a skippable one also needs
the path to run the Rust jobs (`rust` in `ci/paths.txt`). A finding fails the run, which,
like `Hosts`, is fixed forward. Locally:

```bash
cargo nextest run --cargo-profile ci --no-run
strace -f -qq -y -e signal=none -s 400 -e "trace=$(cargo run -q -p reseetz-classify -- trace --syscalls)" \
  -o target/strace.txt cargo nextest run --cargo-profile ci
cargo run -q -p reseetz-classify -- trace target/strace.txt --report
```

The `Strip` workflow strips throwaway copies of the template to fewer components
([strip.md](strip.md)): on main, every preset builds, tests and passes `cargo deny`; on a PR, only
the strip and its leftover check run, unless the PR changes the strip tool. Not part of the `ci`
check either.

`cross` lints the macOS and Windows code. Its toolchain has a cache entry of its own that holds those
two targets' standard libraries, so nothing downloads them again. Its workspace-crate entry holds
both targets' profile directories, so a pull request relints only the crates it changed, for each
([L17](benchmarks.md#ci-work-locally)).

`integration` is one job, not one per Postgres major. The tests take about a second on each major
and the setup and build before them about 30 s, so one job builds once and runs the tests on every major in turn, also
after one failed ([C26](benchmarks.md#ci-wall-time)). Each extra job would also have to get a runner of its own: when the account's
runners are all busy, a run waits for its unluckiest job.

It starts Postgres and Valkey from a step, `scripts/ci/services.sh start`, rather than
as job `services:`. Job services start before the first step, even when no Rust changed. The step
pulls and starts them in the background while the job compiles: one Postgres per major side by
side, major 17 on port 5417. `services.sh wait` then blocks until all are healthy. It fails at once
on a failed pull or a container that stops or turns unhealthy, and after 120 s otherwise. Postgres's
health check asks over TCP, which the image's first-start setup server doesn't listen on.

## My PR is red: is it me?

A pull request's run tests the PR merged with main **as main was when the run started**. If main
was red then, the PR is red for a failure it didn't cause, and fixing main doesn't turn it green:
"Re-run failed jobs" keeps the same merge commit, so it tests the broken base again. Merge main into
the branch (the "Update branch" button) to get a run on the fixed base.

You rarely need to work that out yourself:

- **The `ci` job's summary says whose failure it is.** For each failed job it says whether main was
  red the same way at the base the run tested (fixed since, or not yet), or whether main is green
  there and the failure is likely the PR's. It also names that base and how many commits main has
  moved since. "The same way" means the same job and, where both runs name failed tests (the `test`
  job annotates each one), a test in common. Main's state at a commit is that of its first finished
  run that included the commit.
- **A fix on main refreshes the PRs it helps.** When CI on main goes from red to green, the
  `ci-refresh` workflow finds the open PRs whose last run tested a base main was red at and failed
  the same way, and updates their branches with the App's token, so CI runs again; a push with the
  workflow's own `GITHUB_TOKEN` would start nothing. A PR from a fork, or one that doesn't merge
  cleanly, gets a comment instead; so does every PR when the repository has no App
  (`GH_APP_ID`, `GH_APP_PRIVATE_KEY`); that comment uses the workflow's `GITHUB_TOKEN`, and the
  run summary says `comment failed #N` when GitHub refuses it. A PR red for its own reason is left alone, and so is
  every PR on an ordinary green merge: refreshing all of them would multiply CI by their number.

The matching is `scripts/ci/stale-base.py`, tested on saved API answers
(`scripts/ci/stale-base.test.sh`). Limits: it compares with main's runs, so a failure in a job that
only pull requests run (`semver`) is never attributed to main; it looks back 100 commits; and the
App needs Workflows write to update a branch when main's new commits change a workflow, or that PR
gets the comment.

## Getting a job ready

A pull request's `static`, `lint`, `cross` and `test` start with one step, the
[ci-setup](https://github.com/tinkworks/ci-setup) action. It fetches the code, restores the pinned toolchain
and restores the dependencies at the same time, where `actions/checkout`, the toolchain's cache and
`Swatinem/rust-cache` took turns ([C31](benchmarks.md#ci-wall-time)).

- **A docs-only pull request restores the caches too.** Whether anything Rust changed is known only once
  the code is there, and by then they are nearly done.
- **When a cache fails** (the cache service is down, or an entry is damaged or refused), ci-setup warns on the
  run's page and goes on: it installs the toolchain, and the job builds the dependencies itself.
- **When ci-setup itself fails**, because it couldn't get the code or install the toolchain, the job goes on as
  it did before: `actions/checkout`, then `.github/actions/toolchain`. A dispatch at a branch or tag takes this
  way too, because ci-setup wants a full commit SHA.
- **A VM of the pool** has its toolchain and build already, and only checks out the code.
- **Updating it** is by hand, to the commit that pins the new release's binary. Dependabot would pick the
  release's tag, which still runs the version before it.

`Reads` starts the same way, with the `test` job's dependencies. The jobs of `ci.yml` that only main runs,
and the other workflows, still use `.github/actions/toolchain` and `Swatinem/rust-cache`.

## Caches

Only main's own runs save (pushes, or the schedule for scheduled workflows; never PRs, dispatches or
the merge queue), and never on failure: a cancelled or failed run would otherwise save a half-built
entry that every later run restores.

`Swatinem/rust-cache` does it in the jobs that use it, each with its own `shared-key`. The entries below are
restored by ci-setup or `actions/cache/restore` and saved by an explicit `actions/cache/save`:

- **The pinned toolchain**: the `rust-toolchain.toml` channel's directory under `~/.rustup/toolchains`,
  keyed on that file. ci-setup and `.github/actions/toolchain` look for the same key and path, so the
  Linux jobs share one entry (`cross` has its own, with two more targets); only `ci.yml`'s `static` job saves it, so jobs don't race for one key. On a hit
  nothing is installed: the key hashes the file that names the components, so a hit has them.
  The entry is saved as soon as the install succeeds, so a job that fails later still saves a
  complete entry, never a half-built one. `release.yml` installs with rustup and restores no
  cache, so a release never builds from a cache entry; a workflow on another toolchain file (a
  nightly) keeps plain rustup.
- **The dependencies of `lint`, `cross` and `test`**: one entry per job, keyed on `rust-toolchain.toml`,
  `Cargo.lock`, and every `Cargo.toml` and `.cargo/config.toml`. When one of them changes, but not the toolchain, a
  run starts from the nearest entry (a `partial`), and main's next run saves a new one. Runs after a changed profile
  then rebuild nothing ([C33](benchmarks.md#ci-wall-time)).
  `.github/actions/save-setup` saves it, and first runs `scripts/ci/workspace-cache.sh trim`, which leaves only the
  dependencies' artifacts in `target/`.
  **An entry saved after a `partial` keeps the crates built before the change**, so it grows until the toolchain
  changes ([ci-setup#17](https://github.com/tinkworks/ci-setup/issues/17)). To start over, delete the entries, and
  main's next run saves new ones:

  ```bash
  gh cache list --key deps- --json id --jq '.[].id' | xargs -n1 gh cache delete
  ```

  **A refused entry**, one that would write outside its paths, is replaced by one whose key ends in `-again`.
- **The workspace crates** (`lint`, `cross` and `test`): the dependencies' entry leaves them out, so each job
  rebuilt all of them (benchmarks C6). `scripts/ci/workspace-cache.sh pack` takes the members' files
  from every profile directory under `target/` (pax tar, which keeps sub-second mtimes), with the
  checkout's `git ls-files -s`; the entry is keyed on the job and commit and restored by prefix,
  so a PR gets main's latest. `unpack` extracts it after the dependencies and dates every
  tracked file whose blob matches the entry's commit to 2000-01-01. Files that differ, edits on
  top of the checkout included, keep the checkout's time, newer than any artifact, so cargo
  rebuilds exactly what they feed. Dating everything old would let a PR's changed file look
  older than main's artifact, and cargo would reuse it silently. A changed manifest, lockfile,
  `.cargo/` or toolchain file skips the entry (a full workspace build, as before). The gain
  depends on the PR: an edit in `apps/reseetz` rebuilds one crate, one in `reseetz-core` all of them
  (benchmarks L15). One entry per main push and job. After such a push, `ci.yml`'s
  `cache-prune` job deletes the entries they supersede (`scripts/ci/cache-prune.sh`, which groups
  keys without the SHA as the daily `Audit` sweep does and keeps the newest), so they don't wait a
  day and push the dependency entries out.
<!-- strip:web begin -->
- **The Playwright browser** (web `e2e`): `~/.cache/ms-playwright`, keyed on the installed
  Playwright version. `playwright install-deps --dry-run` simulates the apt install of its whole
  list and names what's missing. A missing library installs the whole list; missing fonts alone
  (the runner image lacks Playwright's CJK, Thai and X fonts) don't, since e2e runs headless,
  compares no screenshots and renders Latin text only. A test that needs those scripts, or a
  screenshot comparison, has to install them.
<!-- strip:web end -->

Budget: 8 GB of GitHub's 10 GB per repository (past 10 GB it evicts the least recently used
entries, CI's own included). The daily `Audit` workflow's `cache` job deletes superseded entries,
older copies of a key whose lockfile hash moved on, then fails above the budget with a table of
groups by size (`scripts/ci/cache-budget.sh`). Over budget: drop or narrow the biggest group's
`shared-key` sharing, or save it from fewer jobs.

## A broken target dir

An odd build failure is often a broken cache, not broken code, and `cargo clean` pays a full cold
rebuild to fix it. Most broken caches have a known signature and a narrow fix.
`scripts/ci/recover.sh <command>` runs a cargo step, matches a failure's stderr against the table,
applies that row's fix once, says what it did, and retries once. CI wraps the clippy, doc and test
steps in it. Locally: `scripts/ci/recover.sh cargo clippy --all-targets`; `--classify <stderr`
only names the signature.

| Signature | Fix | Retry |
| --- | --- | --- |
| `E0460` "found possibly newer version of crate", `E0786` invalid metadata | `cargo clean -p` each crate named (not the toolchain's own), in the step's profile | once |
| an ICE or panic mentioning `rustc_incremental` or the dep graph; "failed to write bytecode" | delete every profile's `incremental/` | once |
| `E0463` can't find crate for `core`/`std` | none: `rustup target add <triple>` is missing | never |
| rustdoc "invalid template", a `trait.impl` file, or a failure to modify `doc/` (simee #1507: a truncated `trait.impl` JS file) | delete `target/doc` and `target/*/doc` | once |
| "No space left on device" | prune every `incremental/`, and each `target/<triple>/` this job didn't build (needs `target-cap.sh stamp` at setup); report free space | only if that freed space |
| "Blocking waiting for file lock" | none: report who holds the lock, never delete it | never |

Anything else, an ordinary compile error or a failing test, fails as it would have: retrying it
changes nothing. Fixes only remove paths inside the target dir (`CARGO_TARGET_DIR`, else
`target/`), and nothing when the target dir is a symlink. Removing `incremental/` keeps cargo's
fingerprints, so the retry recompiles only what changed. CI's `ci` profile sets
`incremental = false`, so in CI the `incremental/` rows find nothing: the ICE row fails without a
retry, and so does a full disk, with nothing to prune. They apply to local and
`dev`-profile builds.

### A persistent target dir

A runner that keeps one target dir between jobs (a self-hosted machine, `CARGO_INCREMENTAL=1`)
needs a size cap, and a cap that empties the whole dir costs the next job a cold rebuild. On
simee's runners most of such a dir was `incremental/` state for crates the last job never
compiled (simee#3232). `scripts/ci/target-cap.sh` caps it narrowly:

- `target-cap.sh stamp` at job setup marks when the job started.
- `target-cap.sh enforce 60G` at job end does nothing under the cap. Over it, it goes in this
  order, measuring after each step and stopping once under the cap: remove each crate's
  `incremental/` dir the job didn't touch; remove all of `incremental/`, this job's too; remove
  each `target/<triple>/` the job didn't build. Only if still over does it empty the dir. On
  simee's Mac runners (232 jobs, cap 60 GB, one target each), of 42 jobs over the cap, dropping
  the untouched dirs was enough for 20, dropping all of `incremental/` for 20 more, and 2 emptied
  the dir (#176).

Without a stamp it can't tell what the job touched or built, so it skips the first and last of
those steps: over the cap it removes all of `incremental/`, then empties the dir if that wasn't
enough. `target-cap.sh` removes
nothing through a symlink, outside the target dir, or from a dir without cargo's `CACHEDIR.TAG`.
"Touched" is a modification time after the stamp, so a file system with coarse times may count a
crate compiled in the stamp's first second as untouched. `target-cap.sh`, `recover.sh` and their
tests run under macOS's own bash 3.2 (no `mapfile`, `${x^^}` or bare empty-array expansion).
This repository's CI runs on hosted runners with a fresh target dir, so nothing here calls it yet.

## Security advisories

The daily `Audit` workflow checks main's lockfiles and keeps one issue open while something is wrong.
`scripts/ci/audit.sh` runs each check and tells three results apart: clean, advisories found, and
broken, when the check itself couldn't run. The issue says "not checked" for a broken one. A pull
request that changes the workflow, the script or the pinned tools runs the checks too. It goes red only for a broken
one, so an advisory published that day doesn't block it.

## Tool versions

Every tool CI installs is pinned in `ci/tools.txt`; `scripts/ci/tools.sh` turns it into
`taiki-e/install-action` and `cargo binstall` arguments, so CI, `make tools` and
`scripts/lint.sh` run the same versions. A tool missing from the file fails the step instead of
installing the latest. Bump by editing the line.

System packages go through `scripts/ci/apt-install.sh <package>...`, never a bare
`apt-get install`: no recommends, no fsync per file, no man-db index rebuild, and a timing line
in the log. On simee the same flags took apt steps from 40–48 s to 7–14 s per job (kaeawc/simee#2647,
a shared CI runner). A large tool with a deep dependency tree is better as a pinned static download
with a SHA-256 check, its version in `ci/tools.txt`.

## Non-Rust lint

`scripts/lint.sh` (`make lint-scripts`, CI job `static`): actionlint (with shellcheck over every
`run:` block), shellcheck over `*.sh`, typos in US English (`_typos.toml`), zizmor at medium and
above (offline: the online audits can't read private action repositories), relative links in every
tracked `*.md` (`scripts/ci/links.py`: the file exists and the `#anchor` is a heading there; no
fetching, so a flaky site can't fail a PR), and the scripts' own `*.test.sh`. Locally a missing
tool is skipped; CI passes `--require`. Not adopted: shfmt (a style-only rewrite of every script)
and yamllint (actionlint already parses every workflow).


## Self-hosted runners

For `ci.yml`'s pull request jobs, see the next section. The Hosts workflow can run its macOS or Windows tests on the repository's own machines. Set the
repository variable `MACOS_RUNNER_POOL` or `WINDOWS_RUNNER_POOL` to the pool's labels as a JSON
array (`["self-hosted","macOS","ARM64"]`); unset, the job uses the hosted runner. The `route`
job (`scripts/ci/runner.sh`, tested by `runner.test.sh`) picks the runner, and uses the pool only
when all three hold:

- the variable is set;
- `github.repository` is the one in `.github/home-repository`. A fork or a transferred copy keeps
  the workflow and can set the same variable, and its jobs would wait for runners it doesn't have;
- the code is the repository's own: a pull request from a fork stays hosted, so outside code never
  runs on the pool's machines.

A repository variable alone isn't a guard, so the name check stays. When it fails, the run gets
a warning naming the expected and the actual repository instead of quietly moving to hosted runners
(found only on the bill). After a transfer or rename, update `.github/home-repository` with the
rest of [the transfer checklist](template.md#transferring-the-repository). Each route decision
is an annotation on the run: a notice when the pool is used or a fork PR is kept off it.

## Pull requests in a VM on your Mac

Off by default. `scripts/ci/vm.py` can run your own pull requests' `ci.yml` jobs in throwaway Linux
VMs on an Apple silicon Mac, with the tools installed and main's build already in `target/`. The
jobs' commands take about 11 s there, on a busy laptop, after an edit that rebuilds every crate
([C21](benchmarks.md#ci-wall-time)). It needs [Lima](https://lima-vm.io), and `gh` signed in as an
admin of the repository.

```bash
scripts/ci/vm.py bake     # build the base VM, a few minutes
scripts/ci/vm.py serve    # serve jobs until Ctrl-C
```

`bake` ends with [a test of the VM's firewall](#the-firewall-test). Read its output before the first
`serve`.

`serve` keeps one clone of the base booted. It sets the repository variable `LINUX_VM_POOL` to your
login when that clone is ready, and deletes the variable when it ends. Each `runs-on` in `ci.yml`
that reads the variable sends a pull request there only if you opened it, from a branch of this
repository, and you started the run. Everything else, forks and Dependabot included, uses GitHub's
machines.

For each such run, `serve`:

1. checks with GitHub's API that the run is a pull request, from this repository, started by you;
2. registers a just-in-time runner for each job that waits for one, good for one job, with a label
   that names the run;
3. starts them in the booted clone, and boots the next one;
4. deletes the clone when the run ends, and the runners that got no job.

While nothing runs, the base catches up with main's code and tools, at most every 10 minutes. After a
change to `ci/vm/lima.yaml` or `ci/vm/provision.sh`, run `bake` again. Two runs go at once,
each with 8 CPUs and 12 GiB, and the run that has waited longest goes next.

**When the queue is long**, GitHub's machines are faster. `serve` estimates the wait for a VM from
how long the last runs took here, and compares it with the 55 s a pull request takes on GitHub's
machines ([C22](benchmarks.md#ci-wall-time)):

- If the next new run would wait longer, it sets the variable to `(paused)`. That is nobody's login,
  so new runs use GitHub's machines. It turns the pool on again after at least 55 s, once nothing
  waits and a VM is free.
- A run that already waits asks for a VM by name, and the variable can't change that. If it would
  wait longer than 55 s, `serve` cancels it and runs it again on GitHub's machines. The same goes for
  a run that got no runner in three VMs or didn't end in 30 minutes, and for every run that is left
  when `serve` ends. If the branch has a newer commit by then, the old run is only cancelled.

Ctrl-C, or closing the terminal, ends `serve`. It then takes 10 to about 90 s to turn the pool off and
move the runs. If GitHub doesn't answer, it says what is left and exits with 1: go on as for a killed
`serve`, below. After closing the terminal you don't see that, so check with `scripts/ci/vm.py status`.

`vm.py off` is final: a running `serve` finishes what waits and doesn't turn the pool on again.

**What protects the Mac, and what doesn't.** This repository is public, and a fork can edit `runs-on`
in its own pull request.

- **Approval is the first barrier.** Keep "Require approval for all external contributors" on in
  Settings → Actions, and read a fork's workflow changes before you approve a run.
- Step 1 never registers a runner for a fork's run. But the labels can be read from public run ids,
  so a job of an approved fork run can already be waiting for the label when your run's runner comes.
  Only approval prevents that.
- In the VM, a hook checks the job's event and kills the runners when it isn't yours. A workflow that
  expects the hook can get around it, so don't count on it.
- Code that gets that far runs beside your run's other jobs, as the same user. It can change their
  results, so **it could turn your `ci` check green**. Main still checks everything after the merge.
- It stays in the VM, which is deleted after the run, mounts nothing of the Mac and forwards no port.
  Jobs have no sudo, and a firewall that only root can change refuses them private networks, the
  Mac's `localhost` included, and all IPv6. Names still resolve through the Mac's resolver.

**What differs from GitHub's machines.** The VM is arm64, so x86_64-only code is first compiled on
main. A pull request that changes a pinned tool or toolchain installs its own version first
(`scripts/ci/vm-tools.sh`).

**When the Mac sleeps or `serve` is killed**, the variable stays on and new runs wait for it. Either
start `serve` again, or turn the pool off with `scripts/ci/vm.py off` and move each waiting run:
`gh run cancel --force <run id>`, then `gh run rerun <run id>` once it has ended. Without `--force`,
the `ci` job would go on waiting, since it has `if: always()`. `status` shows what is there, and
`delete` removes every VM.

### The firewall test

A job must reach the internet, but nothing of the Mac or its networks. `bake` tests that in a clone of
the new image, as the account that runs the jobs, and prints what each check expected and got. Only an
image that passes every check is used, and only then the last one is deleted. If a check fails, or
you press Ctrl-C, the new image is deleted and the last one stays in use. If `bake` is killed, the last
one stays in use too, and the next `bake` or `serve` deletes what is left of the new one.

`serve` does the same each time it catches up with main. `scripts/ci/vm.py check` runs the test on the
image in use, without building one. It registers no runner.

The checks are `firewall()` in `scripts/ci/vm.py`, against the rules in `ci/vm/provision.sh`. If only A or
D fails, the Mac is probably offline or very busy, and nothing else changes. After any other failure a
job may reach the Mac:

- A running `serve` ends. It turns the pool off and moves its runs to GitHub's machines, and says which
  check failed.
- `serve` doesn't start again until `scripts/ci/vm.py check` or a `bake` has passed. Find the cause
  first. `status` says which check failed.

`bake` starts by deleting what a killed `bake` or `serve` left, and needs 20 GB of free disk space.

## Running the dependency tools locally

- `cargo hack --no-dev-deps` rewrites every `Cargo.toml` while it runs and restores the copies it
  took at start when it exits: don't edit manifests while it runs, or the edits are lost.
- `cargo shear --fix` has removed dev-dependencies that tests do use. Run `cargo shear` (report
  only) and fix by hand; run the tests after any manifest change.
