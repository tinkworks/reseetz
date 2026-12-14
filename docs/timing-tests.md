# Timing tests that survive a loaded host

Most tests here never wait: time goes through `reseetz_core::clock::Clock` and sleeps through
`reseetz_core::retry::Sleeper`, so tests drive a fake. This page is for the tests that can't: real
threads, sockets, processes and file descriptors. They run on CI runners shared with other jobs
and on laptops running many worktrees, where a thread can be descheduled for seconds. They have to
pass there too, and fail only when the code is wrong.

`make stress` runs the suite on an overloaded host on purpose
([below](#the-stress-lane)), and the weekly `stress` workflow does the same in CI.

## Rules

**Wait on the event, not on time.**

- No assertion on absolute wall time unless timing is the feature under test.
- Wait on the event or the resource: a counter reached, bytes received, a line logged, CPU time
  used, a connection closed. Wall time is only the cap on that wait, and it is a timeout, not an
  expectation. Use `reseetz_core::wait::until` (async) or `until_blocking` (threads). Their deadline is
  measured by the clock, never by counting polls, and running out fails with the name of what was
  awaited. Waiting then returning silently, so a later assertion fails without saying why, is
  not allowed.
- "N samples must show progress" is a wall-time assertion in disguise: a fixed count of frames or
  iterations assumes the producer's pace. Read until the progress shows, capped.
- Bound durations relative to each other (this step took less than that one), not to a constant.
- A short timeout belongs only in an assertion that a call is refused or times out. A call
  expected to succeed gets a generous cap (`Budget::TEST`, 30 s): a real bug still fails, later.
- Two clocks read at different instants differ by the time between the reads. Compare them only
  with the measured window: read the reference before and after, right beside the value, and
  allow that elapsed time. Read-then-set chains add up each step's elapsed time.

**When a timing test fails only under load, suspect the code first.** It may assume prompt
scheduling: a worker that schedules from a fixed offset bunches its work after a late wake-up, a
grace period on process exit loses output a loaded host hasn't read yet, a "lock is held" probe
sees a child's inherited copy of the descriptor. Loosening the bound hides those bugs. Before
shortening or lengthening a wait, name the constant it comes from; if neither the test nor a
documented grace period sets it, it is a bug to file.

**Make the slow order happen on every host.** A race that only slow runners reach goes unnoticed
on fast ones. Make the test force it: release the producer from the consumer's first observed
check, not from a timer, and wait until a precondition actually holds (the producer is at its
limit, a grandchild started) before acting. A delay shorter than the poll it is meant to outlast
checks nothing.

**Waits that tests can shorten are fields, not `cfg(test)` constants.** A
`if cfg!(test) { .. } else { .. }` constant is compiled at production values when another crate's
tests link it, and a thread-local override reaches only the test's own thread, not workers it
spawns. Make a wait, poll interval or cap a field of the options the caller builds (default:
the production value), carried on the handle dependents hold, as `reseetz_jobs::RunnerConfig` does with
`poll_interval` and `shutdown_grace`. After shortening one, check the test's time as well as its
result. A test that asserts *absence* (nothing written, nothing sent) needs a positive control
before any of its waits is shortened, or it can pass without proving anything.

**Test doubles and teardown.**

- A fake producer's backpressure wait is one short sleep that returns to the loop that checks for
  a stop, never a loop of its own.
- Everything teardown joins or awaits has a cap, so a hang fails by name instead of using up the
  job's time budget.
- A fake never uses a fixed pid, port or path that can exist on the host: bind port 0, use a
  temp directory. A PATH-shim fake must also fake every absolute path the command reads.
- A test helper retries an answer that means "not yet" and fails on any other; a panic inside a
  wait defeats the wait.

**Descriptors and forks.** In a one-process `cargo test` run, any test can fork a child while
another holds a file descriptor, and the child keeps its copy until it execs. A flock released
only by closing its file stays held by that copy; a freshly written executable fails with
`ETXTBSY`. Release locks with an explicit unlock (`File::unlock`) before close, and test a lock
with a writer per key so a lost update shows. nextest's process-per-test hides this whole class,
which is why the stress lane also runs plain libtest.

**Retries stay off.** nextest retries hide exactly these bugs, so no profile retries a failure.
Mark a known-slow test with a per-test `slow-timeout` override in `.config/nextest.toml` instead.

## Worked example

`example_a_real_thread_is_awaited_by_its_event_not_by_wall_time` in
[`crates/reseetz-core/src/wait.rs`](../crates/reseetz-core/src/wait.rs) runs a real producer thread with no
fake clock:

- The producer starts only after the consumer's first check has seen the empty state, so the
  test takes the slow order on every host.
- The consumer waits for the event (every item counted) with `until_blocking`, capped by
  `Budget::TEST`.
- The producer is joined only after the event, so a hang fails by name in the wait.

The tunnel tests (`reseetz_tunnel` unit tests and `settle` in `apps/reseetz/tests/e2e.rs`) wait for
connections to close the same way.

## The stress lane

```bash
make stress                 # whole workspace
make stress ARGS="-p reseetz-core"
```

`scripts/stress.sh` runs the test suite twice under a CPU and fork burner (`stress-ng` when it is
installed, a shell fallback otherwise):

1. **One-process libtest**: `cargo test -- --test-threads=<16 × cores>`, the whole binaries, no
   filter. Fork-window flakes (inherited lock or write descriptors) need neighboring tests'
   threads forking, which only a shared process has.
2. **nextest** with `--test-threads=<4 × cores>`, for timing flakes.

Each pass is bounded by `STRESS_TIMEOUT` (default 30 minutes). Set `STRESS_RUNS` to repeat, and
`STRESS_FACTOR` / `NEXTEST_FACTOR` to change the oversubscription. The instrumented coverage job
is also a load lane in practice: a test that fails only under coverage is a load flake until
shown otherwise.
