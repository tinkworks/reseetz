# Pull-request CI in one second

Research date: 2026-12-12. Toolchain: Rust 1.99.1. Status: exploration with measured spikes; no
tool built. Every number links a row in [benchmarks.md](../benchmarks.md); arithmetic on those rows
is marked "derived".

It builds on the coalesced main CI and per-job dispatch from #97 (`docs/ci.md`,
`scripts/ci/dispatch.sh`, `scripts/ci/result.sh`, `scripts/ci/changes.sh`, `ci/tools.txt`, tear),
merged on 2026-12-12. A running main run is no longer cancelled by a newer push (`cancel-in-progress`
is PR-only). Pushes that land while a run is going wait, and the next run covers all of them
together (coalesced), so every merge is checked within at most two runs. That's the backstop the
argument below relies on.
The baseline rows (C1–C9) were measured before #97 merged.

> **Updated the same day:** this note timed the whole suite. Checking only the changed crate (format,
> clippy and its unit tests) takes 0.30–0.46 s on a machine that already has the build
> ([U6](../benchmarks.md#one-target-at-a-time)). That leaves out the crates that depend on it, and the
> checkout and cache restore a fresh machine needs first.

## The short answer

- **A GitHub-hosted job can't answer in one second.** The fastest job in a week of runs finished
  5 s after its run was created, and the median job waited 2 s just to start
  ([C3](../benchmarks.md#ci-wall-time)). So a one-second check is not an Actions job.
- **No executor here can run the whole suite on changed code in one second, even on a warm machine.** On an
  always-warm machine, a one-line edit takes 3.9–4.6 s to reach a verdict
  ([L13](../benchmarks.md#ci-work-locally)). Running the tests alone takes 2.15 s
  ([L4](../benchmarks.md#ci-work-locally)), and the slowest single test takes 1.18 s
  ([L5](../benchmarks.md#ci-work-locally)).
- **So a one-second PR check has to verify work that finished before the check started.** It does
  three things:
  1. computes the PR tree's input key from git's blob ids: 3–14 ms
     ([K1](../benchmarks.md#fast-check-spikes));
  2. finds a verdict for that key: a signed attestation from the pre-push gate (verification
     takes 1.3 ms, [K3](../benchmarks.md#fast-check-spikes)), or a cache entry from main or an
     always-warm machine;
  3. posts the check. This runs from a webhook receiver, not a runner. The two GitHub REST calls
     it needs cost about 0.3 s each from our cloud VM ([K4](../benchmarks.md#fast-check-spikes)).

  The remaining unknown is webhook delivery time, which is
  [not yet measured](../benchmarks.md#not-yet-measured).
- **What the green claims:** the holder of a trusted key says these checks passed on exactly
  this tree. Main's coalesced run re-checks every merge from scratch, in 52 s at the median
  ([C9](../benchmarks.md#ci-wall-time)). The worst case is waiting behind a run that is already
  going: about two runs, roughly 3.5 min at the slowest run seen (derived from C9's range).
- **The Actions path can get cheap wins without trust changes.** Three items are waste today:
  installing the toolchain in every Rust job (8.6 s), recompiling every workspace crate (7.4 s),
  and keeping a release build and a Playwright install on the PR's critical path
  ([C5](../benchmarks.md#ci-wall-time), [C7](../benchmarks.md#ci-wall-time),
  [C8](../benchmarks.md#ci-wall-time)). Removing them brings the PR `test` job close to the
  runner floor. That doesn't reach one second.

## 1. Baseline

### On GitHub Actions (a week of PRs)

A PR's `ci.yml` run takes 50.5 s at the median, with a p90 of 88 s
([C1](../benchmarks.md#ci-wall-time)). `web.yml` is the slowest PR workflow at 75 s
([C2](../benchmarks.md#ci-wall-time)). The `build` job (a release build of `reseetz`) is the
critical path in 23 of 40 runs. Its compile alone takes 23.9 s
([C7](../benchmarks.md#ci-wall-time)).

The PR `test` job takes 32 s ([C4](../benchmarks.md#ci-wall-time)). By stage, warm
([C5](../benchmarks.md#ci-wall-time)):

| Stage | Median | Share of the 32 s | Waste? |
| --- | --- | --- | --- |
| Queuing (job created → started) | 2 s | 6% | floor |
| Runner start ("Set up job") | 1.5 s | 5% | floor |
| Checkout | 1 s | 3% | floor |
| Toolchain install (`rustup` fetches 1.99.1; the image has only stable) | 8.6 s | 27% | **yes** |
| Tool install (nextest, prebuilt) | ≤ 1 s | 3% | small |
| Cache restore (185 MB) | 3.6 s | 11% | partly |
| Compile (12 workspace units, 0 dependencies, [C6](../benchmarks.md#ci-wall-time)) | 7.4 s | 23% | **yes**, on unchanged crates |
| Link | inside compile: about 1.6 s of CPU across 15 links ([L10](../benchmarks.md#ci-work-locally), local) | — | no (already rust-lld) |
| Test execution | 1.1 s | 3% | no |
| Cache save | 0 s on PRs | 0% | — |
| Upload and teardown | 1 s | 3% | small |

The same 8.6 s toolchain install appears in `lint`, `build`, `coverage`, `fmt` and Web `e2e`
([C5](../benchmarks.md#ci-wall-time); step medians of 8–9 s in each). Every Rust job pays it.

### Locally (`cloud-4b`, cold and warm)

| State | `test` job work | Row |
| --- | --- | --- |
| Empty `target/` | 34.6 s | [L1](../benchmarks.md#ci-work-locally) |
| Dependencies built, workspace crates not (what CI restores) | 10.5 s | [L2](../benchmarks.md#ci-work-locally) |
| One-line edit in `reseetz-core` · `reseetz-tokens` (`ci` profile) | 9.37 · 7.63 s | [L6](../benchmarks.md#ci-work-locally) |
| Nothing changed | 3.07 s | [L3](../benchmarks.md#ci-work-locally) |
| Test execution only | 2.15 s | [L4](../benchmarks.md#ci-work-locally) |
| Always-warm, incremental dev profile, one-line edit | 3.9–4.6 s | [L13](../benchmarks.md#ci-work-locally) |

By crate ([L7](../benchmarks.md#ci-work-locally), [L8](../benchmarks.md#ci-work-locally)):

- **Cold:** the build is bounded by `rustls` (15.4 s, built at opt-level 2 in dev) and `ring`'s
  build script. No workspace crate starts before 12.0 s.
- **CI-warm:** the whole build takes 7.3 s. The last 4 s are the `reseetz` app's three large targets
  (the bin, its unit tests and `e2e`), each 3.8–4.0 s, compiled in parallel. `reseetz-core`'s test
  target takes 0.74 s. The serial bottleneck is the app crate, not `reseetz-core` (relevant to #67).

### Where the seconds go once the waste is gone

Remove the toolchain install, the recompile of unchanged crates and the release build from the PR
path. What's left in a GitHub-hosted job is about 3.5 s of queuing and runner start, 1 s of
checkout, 1–2 s of tests and about 1 s of teardown (derived from C5). Five seconds is the floor
anyone has observed ([C3](../benchmarks.md#ci-wall-time)). After that:

1. **The runner itself:** queuing plus setup, 3.5 s median, p90 about 8 s (C3, C5). Only leaving
   Actions removes it.
2. **The slowest test:** 1.18 s ([L5](../benchmarks.md#ci-work-locally)), the release-script e2e
   test that builds scratch git repositories and shells out to bash, git and python. No amount of
   sharding gets the test phase under it.
3. **The `reseetz` app crate:** about 4 s of the CI-warm build, and it rebuilds after almost any change
   ([L7](../benchmarks.md#ci-work-locally)). Every crate is one of its dependencies.

## 2. What one second allows

The floors, measured:

| Step | Cost | Row |
| --- | --- | --- |
| A GitHub-hosted job from run creation to done | ≥ 5 s (median queue alone 2 s) | [C3](../benchmarks.md#ci-wall-time) |
| Compute the input key from `git ls-tree` | 3.1 ms warm, 14 ms cold cache | [K1](../benchmarks.md#fast-check-spikes) |
| Same, reading every file | 4.4 ms, 25 ms | [K2](../benchmarks.md#fast-check-spikes) |
| Verify an Ed25519 attestation in a fresh process | 1.3 ms | [K3](../benchmarks.md#fast-check-spikes) |
| One GitHub REST call (tree, or check runs) | 0.31–0.34 s | [K4](../benchmarks.md#fast-check-spikes) |
| Webhook delivery, posting a check run | not yet measured | — |
| Warm machine: edit → verdict | 3.9–4.6 s | [L13](../benchmarks.md#ci-work-locally) |

So one second leaves room for about two REST calls plus webhook delivery. The key and the
signature are free by comparison. A key doesn't even need a checkout: the trees API returns every
blob id (K4), and that is all the key hashes.

One second is reachable, then, only when the answer already exists. There are three sources:

| Option | Where the green comes from | Push → green |
| --- | --- | --- |
| **A. Result cache** | A trusted executor (main CI, the warm machine) ran this job on these exact inputs earlier | A webhook responder: one-second target, unmeasured: two REST calls (≈ 0.3 s each, K4) plus webhook delivery (not yet measured). An Actions job: at least 5 s (C3) |
| **B. Pre-push attestation** | The author's gate (#78) ran the checks and signed `(key, checks, tools, result)` | same as A |
| **C. Always-warm machine** | It ran the checks on the pushed tree after the push | 3.9–4.6 s plus transfer (L13), not one |

C only meets one second for work the machine had already done: a branch it was following, or a
tree the agent sent it before pushing. Then it is A with the machine as the trusted writer.

### Trust model

| | A. Result cache | B. Pre-push attestation | C. Always-warm machine |
| --- | --- | --- | --- |
| **The green claims** | "A trusted run passed on an input set with this key" | "The key holder says these checks passed on this tree" | "The machine ran the checks on this tree" |
| **Who can forge a green** | Anyone who can write the store: a workflow running on main with cache write, a maintainer. A key collision is infeasible (SHA-256). | The author: holding the key, they can sign without running anything. Also anyone who steals the key. | Whoever controls the machine or its credentials |
| **Honest-but-wrong greens** | **An incomplete key**: an input the key leaves out changes, and an old pass is served. This is the real risk. K7 shows a crate-graph key misses run-time reads in 17 of 40 changes. A flaky pass is cached too. | A dirty working tree (uncommitted or ignored files read by tests), a different local toolchain or tool versions, or local state (a `target/` reused across worktrees: [baked paths](../development.md#baked-paths)) | Incremental-build bugs and state left over from earlier builds (baked paths again). A different OS image than CI. |
| **Mitigation** | Only executed runs record, never cache hits. A later failure on the same key poisons it (modeled: `tools/ci-spikes/src/cache.rs`). Main runs with an audit of undeclared reads (§3, tool 4). The image version is in the key. | Sign the tree id, not the working copy. Run the gate in a clean worktree of the commit. Put the tool versions (`ci/tools.txt` hash) and the toolchain in the statement. Keep an allowlist of signer keys in the repository, with reviewed changes. | The machine signs like B, and main rebuilds from scratch |
| **What main's coalesced CI catches, and when** | Everything: it runs every job with no cache and no attestation, on the merged tree. It does so within one run of the merge (C9: 52 s median), or two if a run was already going. | Same | Same |

The repository already limits interaction to collaborators, and AGENTS.md lets them push to main
directly. So B grants no one a green they couldn't already get by pushing. The new risk is honest
mistakes, and main is the net for those. An outside contributor's PR (a fork) gets no fast path.

**Checks no PR may skip, whatever the fast path says:**

- **The verification itself.** The tree in the statement or cache entry must equal the PR's merge
  tree. Its signer must be on the allowlist, and its check set must cover the required jobs.
- **Release PRs.** Merging one publishes ([AGENTS.md](../../AGENTS.md)), and forward-fixing a
  published crate isn't possible. These PRs run full CI every time. The same goes for anything
  `scripts/release/publish.sh api` (semver) flags.
- **Workflow and CI-policy changes.** These cover `.github/workflows/*`, `ci/tools.txt`,
  `deny.toml` and the signer allowlist. A merged workflow runs with main's permissions before main
  can judge it, and the fast path's own rules live in these files. Run `scripts` (actionlint,
  zizmor) and full CI on them.
- **The dependency policy (`deny`).** It reads only `Cargo.lock` and costs 0.59 s with the
  advisory database already fetched ([L12](../benchmarks.md#ci-work-locally)). It guards the
  supply chain, which a forward fix can't undo once a dependency has run in CI with secrets. Cache
  it by `(Cargo.lock, deny.toml, advisory-db revision)`, but never skip it.
- **Anything from a fork.**

Everything else can come from A or B on a PR, as long as main runs it.

## 3. The tools, wide then ranked

### Candidates considered

| Candidate | Verdict | Why |
| --- | --- | --- |
| Content-addressed result cache | **build** (2) | The only way unchanged inputs answer instantly. Also stores attestations. |
| Test impact analysis by crate graph | **only as a key definition** | Saves little: the median change still selects 82% of tests even with traced run-time reads ([K6](../benchmarks.md#fast-check-spikes)). Unsound without them: 17 of 40 changes skip a test that reads a changed file ([K7](../benchmarks.md#fast-check-spikes)). |
| Per-test coverage maps (llvm-cov per test) | not now | Precise selection of tests that are already fast (L4). The cost is an instrumented build per change. Tests read files outside any crate (K5), which coverage maps don't capture. |
| Always-warm build and test daemon | **build** (5), as a trusted executor | Removes about 20 s of toolchain install, cache restore and recompile per job (derived from C5). Doesn't reach one second (L13). |
| Pre-push verification with attestations | **build** (1) | The only path that gives changed code a one-second check |
| Rust change classifier replacing `changes.sh` | **build** (4), as the input-set source | Needed for sound keys |
| Per-crate clippy, rustdoc, cargo-hack caching | fold into (2) | Warm clippy takes 2.5 s ([L12](../benchmarks.md#ci-work-locally)). A per-crate key is the same mechanism. |
| mold or wild (#66) | **don't** | rustc 1.99 already links with rust-lld. mold matches it: 1.49 vs 1.50 s of linking per build, and its wall time is within noise ([L9](../benchmarks.md#ci-work-locally), [L10](../benchmarks.md#ci-work-locally)). Only bfd is slow (6.7 s). |
| codegen-units tuning (#31) | **no effect in CI** | The `ci` profile sets `incremental = false`, and rustc already defaults to 16 units for non-incremental builds. #31 is about dev builds. |
| Splitting `reseetz-core` (#67) | **not the bottleneck** | Its test target takes 0.74 s. The `reseetz` app's three 4 s targets close the build ([L7](../benchmarks.md#ci-work-locally)). |
| cranelift for test builds | untested | Needs nightly, against the pinned stable toolchain. [Not yet measured](../benchmarks.md#not-yet-measured). |
| Sharding with nextest archives | **don't** | Tests take 1.1 s in CI (C5). A second runner costs at least 5 s (C3). |
| Bazel, Buck2 remote execution | borrow ideas | Hermetic per-action keys and sandboxed actions are the principled form of tools 2 and 4. Adopting the build system is out of scope for a cargo template. |
| sccache (local or GHA backend) | possible quick win | Could restore the 12 workspace units instead of rebuilding them (C6). [Not yet measured](../benchmarks.md#not-yet-measured) in CI. |
| Nix | borrow the idea | It hashes the toolchain and tools into the key, as `ci/tools.txt` plus `rust-toolchain.toml` already pin them. |
| rust-analyzer's salsa, cargo build plans | no | Neither gives a verdict cache across machines |
| GitHub merge queue | an alternative backstop | `ci.yml` already runs on `merge_group`. If the queue is on, full CI runs before merge, so main never goes red. Merges then wait about 50 s (C9). That suits a fast PR check better than fixing forward does. An owner question (§6). |

### Ranking

Savings are the PR's push-to-green for the PRs each tool covers. "Derived" means computed from the
cited rows.

| Rank | Tool | Expected savings | Cost | Risk | Depends on |
| --- | --- | --- | --- | --- | --- |
| 0 | **PR-path trims** (#103) in the existing workflows. Install the pinned toolchain from a cache or image. Restore workspace crates (sccache or per-crate cache). Take the release `build`, `coverage` and the Playwright install off required PR checks; main still runs them. | `ci.yml` PR critical path from 41.5 s (`build`, C7) to about 16 s, the `test` job without toolchain install and recompile (derived: C4 − 8.6 − 7.4 s from C5); a toolchain or sccache restore costs something back, not yet measured | Small: workflow edits | Low. Main still runs everything (needs #97). | #97 |
| 1 | **`reseetz-ci attest`** (#104): the pre-push gate signs `(tree key, checks, tools hash, result)`. A verifier checks it. | Every attested PR: one REST call plus a 1.3 ms verify. Through the responder (3): the one-second target, unmeasured (K4 gives its floor). As an Actions job: at least 5 s (C3). | Small. Spike: 117 lines (`src/attest.rs`, `src/bin/attest.rs`) on `ring`, already a dependency. | Self-attestation, see the trust model. A dirty tree. | #78 (the gate), a signer allowlist, #97 |
| 2 | **`reseetz-ci key` + verdict store** (#105): per-job input keys from git blob ids, with verdicts stored by key (a git ref namespace, or an Actions cache entry per key) | Unchanged input sets answer instantly: re-runs, rebases, reverts, and jobs whose inputs a PR didn't touch. 4 of 40 changes needed no tests at all under the strict classifier (K6 data). | Medium | An incomplete key, mitigated by tool 4 | Tool 4 for sound input sets |
| 3 | **`reseetz-ci respond`** (#106): a GitHub App webhook receiver that computes the key, looks up 1 or 2, and posts the required check | From the Actions floor (≥ 5 s, C3) toward the one-second target: two REST calls of ≈ 0.3 s each (K4) plus webhook delivery, unmeasured. Webhook delivery is [not yet measured](../benchmarks.md#not-yet-measured). | Medium: needs an always-on endpoint and an App | Availability. If it is down, a fallback Actions job posts the same check in 5–9 s. Require the check from that App only, so a plain status can't satisfy it. | 1 or 2; an owner decision on hosting |
| 4 | **Input-set classifier in Rust** (#107), replacing `changes.sh`. Compile inputs come from cargo's dep-info (`.d`) files plus the crate graph. Run-time reads are declared, and main audits them (strace as in K5, or a read-only sandbox) and fails on an undeclared read. | Makes 2 sound and widens its hits. As test selection alone, small (K6). | Medium-high | Dynamic traces miss reads on branches the run didn't take. The audit on main turns those into red mains rather than silent greens. | — |
| 5 | **Always-warm runner** (#108): a self-hosted machine with a hot `target/`, the pinned toolchain and tools, that runs the PR's jobs and records verdicts as a trusted writer | A changed PR's `test` work from 32 s (C4) to about 4 s (L13) | A machine and its operation (#39, #40) | Stale incremental state and baked paths; self-hosted runner security | An owner decision |
| 6 | **Faster release-script tests** (part of #103): the 1.18 s test (L5) and its siblings shell out to git, bash and python | Lowers the floor under test execution (2.15 s, L4), which no executor can beat while one test takes 1.18 s | Small | None | — |

Not worth building now: mold/wild, codegen-unit tuning for CI, test sharding, a `reseetz-core` split,
and per-test coverage maps (reasons above).

## 4. Spike results

All spike code is in `tools/ci-spikes`. It is its own cargo workspace, so the template's lockfile,
`deny` policy and CI are untouched. Its only dependency is `ring` at the root's version; tear is
the dev-dependency. The measurement scripts are in `tools/ci-spikes/scripts`.

```bash
cd tools/ci-spikes && cargo test && cargo build --release
```

**Input keys** (`src/key.rs`, `src/bin/ci-key.rs`). The key is SHA-256 over the job id, the out-of-tree
values (runner image version) and each input's `(path, mode, blob id)` from `git ls-tree -r`. The
fields are length-prefixed and sorted by path. 164 of the 243 tracked files are inputs to `test`.
Computing the key takes 3.08 ms warm and 14.3 ms with the page cache dropped. Reading and hashing
every file instead takes 4.39 and 24.8 ms ([K1, K2](../benchmarks.md#fast-check-spikes)). At this
repository's size either is free. The blob-id form needs no checkout, because the REST trees API
returns the same ids (K4). A tear property test checks four things: order doesn't matter; changing
the mode, blob, path or presence of any input moves the key; changing a non-input doesn't; and the
job id and runner image are part of the key. Planting a bug (dropping `mode` from the hash) makes
it fail with a shrunk counterexample.

```bash
hyperfine -N --runs 20 --warmup 3 tools/ci-spikes/target/release/ci-key \
  'tools/ci-spikes/target/release/ci-key --read-files'
```

**Attestations** (`src/attest.rs`, `src/bin/attest.rs`). Ed25519 via ring, over a text statement
`reseetz-attest v1 / key / checks / tools / result`. A fresh process verifies one in 1.27 ms
([K3](../benchmarks.md#fast-check-spikes)). A changed tree, result or signer is rejected (unit
test). Not measured: `ssh-keygen -Y verify`, which would let git's SSH signing keys double as
signer keys. It isn't installed on `cloud-4b`.

```bash
A=tools/ci-spikes/target/release/attest
PK=$($A keygen k.pk8); KEY=$(tools/ci-spikes/target/release/ci-key)
SIG=$($A sign k.pk8 $KEY fmt,lint,test $(sha256sum ci/tools.txt | cut -c1-64))
hyperfine -N --runs 50 "$A verify $PK $SIG $KEY fmt,lint,test <tools-hash>"
```

**Verdict store** (`src/cache.rs`). It serves a pass only when a trusted, executed run passed on
the key and no trusted run has failed on it since. Cache hits never record, so a wrong entry can't
copy itself forward, and a failure after a pass poisons the key. A tear model test drives random
sequences of records, cache hits, untrusted writers, flaky results and clears over four keys. After
every step it checks each key's lookup against the action history, not against the cache's own
state. The test fails on both planted bugs: recording cache hits, and not poisoning on a later
failure.

**Run-time reads and impact replay** (`scripts/trace-reads.sh`, `rtreads.py`, `impact.py`).
strace over the whole nextest run attributes every `open`, `stat` and `exec` to the test process
that caused it, child processes included. 17 of 119 tests read repository files at run time: 162
paths, including `scripts/`, `desktop/`, `sql/`, `README.md` and `docs/benchmarks.md`
([K5](../benchmarks.md#fast-check-spikes)). Replaying three classifiers over main's 37 commits and
the 3 open PRs ([K6, K7](../benchmarks.md#fast-check-spikes)):

| Classifier | Tests selected, median | Changes with no tests | Unsound? |
| --- | --- | --- | --- |
| Crate graph only | 3% | 20 of 40 | yes: misses a run-time reader in 17 of 40 |
| Crate graph, any other file = everything (like `changes.sh`) | 95% | 3 of 40 | no |
| Crate graph + traced run-time reads + global config | 82% | 4 of 40 | only as complete as the trace (hence the audit in tool 4) |

PRs here are wide. Most touch `AGENTS.md`, `CHANGELOG.md`, `README.md` or `ci.yml` along with
`apps/reseetz`, whose 40 tests (the slowest ones) follow any change to a crate it depends on. Test
selection is not where the time is.

Limits: the replay uses today's test counts for older commits. The trace covers one run's code
paths. Each test-process tree is traced as a unit, so a file opened by a shared helper process
would be missed.

## 5. A path to one second

1. #97 (the backstop) has landed; next, the PR-path trims (tool 0). PRs get faster with no trust change.
2. Tool 4's run-time read audit on main, starting as a report. Then tool 2 keyed on it, read by an
   Actions `verify` job. Unchanged inputs answer in one Actions job (at least 5 s, C3).
3. Tool 1 in the #78 gate. Attested PRs answer through the same `verify` job (at least 5 s, C3).
4. Tool 3, if an always-on endpoint is acceptable. Steps 2–3 then answer without a runner; the push-to-green time is a target until webhook delivery and posting a check are measured. Keep the
   `verify` job as a fallback.
5. Tool 5, if a machine is acceptable. It writes verdicts for unattested PRs about 4 s after a
   push.

At each step, main runs every job from scratch on every merge range, and `dispatch.sh` bisects a
red main.

## 6. Open questions for the owner

1. **Can we run something always-on?** A webhook endpoint (tool 3) is what takes the check off
   Actions (at least 5 s, C3) and toward the one-second target. A build machine (tool 5) is what makes unattested PRs fast. Either, both or neither?
2. **Whose signatures count?** Per-person or per-agent keys in a committed allowlist, or a single
   key held by the gate in agent VMs? Who reviews changes to the allowlist?
3. **Which checks stay on every PR?** The proposal above: verification, `deny`, release PRs in
   full, workflow and CI-policy changes in full, and forks in full. Add semver, or the Web lint?
4. **Forward fix or merge queue?** With a one-second PR check, a red main is more likely. Turning
   on the merge queue (already wired) moves the full run before the merge, at about 50 s per merge
   (C9). Fixing forward keeps merges instant.
5. **How long may main stay red?** C9 says a bad merge is judged within about one to two main runs.
   Is that acceptable for agents merging many PRs an hour, or should fast-pathed merges be rate
   limited?
6. **Is the coverage job (#64) a required PR check?** It costs a second instrumented build. Main
   could own it alone.
