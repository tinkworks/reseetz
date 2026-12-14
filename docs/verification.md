# Verification

Which checker to aim at which kind of bug, and where it runs so that it costs no runner slot.
Formal tools pay for themselves in a Rust workspace only when they are aimed narrowly: one design,
one lock-free protocol, one piece of arithmetic on untrusted input. Aimed at a whole crate, they
either don't finish or need a proof project nobody maintains.

## The ladder

| Tool | Aim it at | Example here | Pull requests | Nightly |
| --- | --- | --- | --- | --- |
| Unit, property and model tests (tear) | every parser, codec and state machine | `props`/`model` modules ([development.md](development.md#property-and-model-tests)) | every Rust change, fixed seed | 50,000 cases, random seed |
| Fuzzing (`cargo fuzz`) | parsers of network input | `fuzz/` ([fuzzing.md](fuzzing.md)) | 30 s per target, when a fuzzed parser changes | 10 min per target <!-- strip:fuzz --> |
| TLA+ (TLC) | a design with several actors and crash exits, before its code | [`JobLease.tla`](verification/JobLease.tla): reseetz-jobs' claim, rescue and finish | safety config, when a spec changes | every config, liveness included |
| loom | a lock-free protocol's atomic steps, in one dependency-free module | `reseetz_core::quota`: `reseetz loadgen`'s request budget | when that module changes | every loom test |
| Kani | arithmetic and bounds on untrusted input | `reseetz_tunnel::target::unhex`: a `%XY` escape's byte | none; a push to main runs the harnesses of a crate whose source changed | every harness <!-- strip:tunnel --> |

Climb only as far as the bug needs. Tests and fuzzing cover what can be run; TLC covers a design
that has no code yet; loom covers interleavings no test run will hit; Kani covers every value of a
few bytes where a test samples some.

### Measured elsewhere

The table that set this placement comes from a spike in another project, kaeawc/simee (#2792,
#2793 and a comment on #2285), on 2026-12-08, on an Apple M3 Max. These are that project's
results, not this repository's (their timings are in those issues):

| Tool | Target | Result |
| --- | --- | --- |
| TLA+ (TLC 1.8.0) | a lease/lock/release design, before its code existed | 2 design gaps found, 1 rule shown load-bearing |
| loom 0.7 | a shared-memory seqlock, its exact orderings | passes; both removed-fence regressions caught |
| Kani 0.68 | a targeted harness on a header decoder's arithmetic | a real u64 overflow found |
| Kani | a whole-decoder harness (32 symbolic bytes, `String` errors, `format!`) | did not finish |

This repository's own timings of the examples are rows V1–V4 in
[benchmarks.md](benchmarks.md#formal-checks).

## Placement

No check gets a per-PR job of its own. Each is a step inside a job that already runs, gated on the
paths it checks (`scripts/ci/changes.sh` prints `tla`, `loom` and `kani` beside `rust`), and the
slow configurations run in the nightly `Properties` workflow's `formal` job:

| Check | Step in | Runs on a PR when | Pushes to main | Nightly (`properties.yml`) |
| --- | --- | --- | --- | --- |
| TLC, `<Spec>.cfg` | `ci.yml` `static` | `docs/verification/`, `scripts/verify.sh`, `ci.yml` or the tool pins change | yes | every `*.cfg` |
| loom | `ci.yml` `cross` | a file with `cfg(loom)` tests, its crate's manifest, the lockfile, `scripts/verify.sh` or `ci.yml` changes | yes | yes |
| Kani | `ci.yml` `lint` | never | a source file of a crate with `cfg(kani)` harnesses changes: that crate's harnesses | every harness |

The same commands run locally. A missing tool prints what was skipped (CI passes `--require`):

```bash
scripts/verify.sh tla                # TLC on each <Spec>.cfg (needs java; fetches the pinned jar)
scripts/verify.sh tla-all            # every config, liveness included
scripts/verify.sh loom               # each crate's loom_tests, under --cfg loom
scripts/verify.sh kani [crate...]    # Kani harnesses (default: every crate with one)
git diff --name-only --no-renames origin/main... | scripts/ci/changes.sh --stdin   # which of them it touches (a PR runs no Kani)
```

There is no pre-push hook in this repository yet; run the line for what you changed.

## TLA+: designs before code

A design with several actors that can crash, retry or time out has interleavings no test run
covers. Write a small spec of the design before the code, let TLC check every interleaving of a
small model in seconds ([V1, V2](benchmarks.md#formal-checks)), and settle the design while it is
still cheap to change.

[`docs/verification/JobLease.tla`](verification/JobLease.tla) models reseetz-jobs: one job row,
competing workers that claim it (`fetch`), finish it (`complete`, `fail`, `snooze`) or crash, and
the rescuer that makes a running row available again. It models the code as it is; time is left
out, because without a heartbeat a live worker can always be slower than `rescue_after`. The specs
sit under `docs/` because they are design documents: a spec change runs TLC and none of the Rust
jobs.

| Config | Checks | Runs |
| --- | --- | --- |
| [`JobLease.cfg`](verification/JobLease.cfg) | a runnable row has an attempt left, a running row was claimed, `completed` and `discarded` are final | PRs |
| [`JobLease.liveness.cfg`](verification/JobLease.liveness.cfg) | every job finishes when handlers complete or fail (one that snoozes forever may) | nightly |
| [`JobLease.fenced.cfg`](verification/JobLease.fenced.cfg) | the fix for the known gap below | nightly |

Conventions: `<Spec>.cfg` is the safety config PRs run and stays at seconds; `<Spec>.<name>.cfg`
runs nightly. Bound an unbounded model with a `CONSTRAINT`, and spell out the final state (`Quiet`
in `JobLease.tla`) so that TLC's deadlock check still flags any other stuck state. Check that a
property has teeth: drop the fairness it relies on, or the guard it protects, and watch it fail
(without `WF_vars(Rescue)`, a crashed worker's job never finishes).

TLC is pinned to the 1.7.4 release (`ci/tools.txt`, checksum in `ci/tools.sha256`): the TLA+
project's `v1.8.0` download is a pre-release rebuilt every day, so it can't be checksummed.

### The known gap

`complete`, `fail` and `snooze` update a row `WHERE id = $1 AND state = 'running'`. After a
rescue and a new claim, the row is running again, so a worker still holding the old run decides
the new one. TLC finds it in four steps: worker A claims the job, the rescuer makes it available,
worker B claims it, and A's `complete` marks it completed while B still runs it. A stale `fail`
can discard B's run or make the job available beside it, and a stale `snooze` refunds B's attempt.

`OnlyTheCurrentRunDecides` states the rule; uncomment it in `JobLease.cfg` to see the trace.
`JobLease.fenced.cfg` checks the fix before it is written: with the guard also matching the attempt
the worker was handed (`Fence = "attempt"`, `AND attempt = $2`), TLC finds no stale outcome in its
model (three workers, up to ten claims), though `snooze` makes attempt numbers repeat; no new
column would be needed. reseetz-jobs does not have that fence yet; the spec records the gap rather than
failing a check on it.

## loom: lock-free protocols

Code that shares state through atomics, not a lock or a channel, is correct only under every
interleaving and every reordering the memory model allows. loom runs a test under each of them.

The pattern avoids a workspace-wide shim:

- The protocol's few atomic steps live in one module with no other dependencies, in a crate with
  few dependencies. `reseetz_core::quota` holds `reseetz loadgen`'s request budget: a stop flag and a ticket
  counter that hands out exactly `--requests` tickets across all workers.
- The module takes its atomics from `loom` under `cfg(all(loom, test))` and from `std` otherwise.
  loom is a `[target.'cfg(loom)'.dev-dependencies]` entry, so ordinary builds never compile it.
- Its tests sit in a `loom_tests` module under `#[cfg(all(test, loom))]`.
  `RUSTFLAGS="--cfg loom"` changes every unit's flags, so it rebuilds the whole dependency tree of
  the crate under test (`scripts/verify.sh loom` uses `target/loom`, so the main build is kept):
  in `reseetz-core` that is serde, base64 and loom's own tree ([V3](benchmarks.md#formal-checks)).

`quota`'s loom tests check that workers share exactly the budget and that a stop racing them never
overspends. `a_check_then_act_quota_is_caught` runs loom on the broken version, a load and a store
in place of `fetch_add`, and expects the failure: proof that the model would catch that regression.

`cargo deny` does not see loom's dependencies: `cfg(loom)` is no target's cfg, so the policy's
target list prunes them. Its Windows-only subtree (`generator`) would bring a second `windows-link`;
loom only ever runs on Linux here.

## Kani: arithmetic on untrusted input

Sizes, offsets and values from the network, files or the CLI go through checked math
(AGENTS.md). Kani proves, for every value of the bytes under test, that the math neither overflows
nor refuses valid input. The harness rule: build a valid input, or call the small function that
does the arithmetic, and make only the fields under test symbolic. Never push a whole symbolic
buffer through a parser and its UTF-8 checks, allocations and `format!` paths: it does not finish.
Here, a harness with just two symbolic bytes inside a four-byte host, run through
`percent_decode`, did not finish here: the solver ran out of memory.

<!-- strip:tunnel begin -->
`reseetz_tunnel::target::unhex` decodes a `%XY` escape's two hex digits with checked math. Its
harness, `unhex_decodes_exactly_the_hex_pairs` in a `#[cfg(kani)] mod proofs`, proves over all
65,536 byte pairs that two hex digits decode to the byte they spell and anything else is refused;
the rest of the path codec stays with the property tests and the fuzzer. It runs in under two
seconds once built ([V4](benchmarks.md#formal-checks)).
<!-- strip:tunnel end -->

`cfg(kani)` and `cfg(loom)` are declared in the workspace's `unexpected_cfgs` check, so clippy
stays clean.

Install Kani at the pinned version; `cargo kani setup` downloads its own nightly toolchain and
solver bundle:

```bash
cargo install --locked "kani-verifier@$(scripts/ci/tools.sh version kani-verifier)" && cargo kani setup
```

## Not worth it here

- **Lean 4**: a separate proof project, in another language, that nobody maintains beside the code.
- **Verus, Creusot, Prusti**: each needs its own toolchain or accepts only a subset of Rust, and
  Prusti has gone stale.
- **Miri where the `unsafe` is FFI or mmap**: it can't execute foreign calls. Miri stays on the
  boundary crates whose `unsafe` it can run ([unsafe-boundaries.md](unsafe-boundaries.md)).
