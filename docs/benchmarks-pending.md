# Not yet measured

Claims with no number until a row in [benchmarks.md](benchmarks.md) backs them.

This file holds only independent `- ` bullets: no tables, headings or text whose meaning depends
on order. `.gitattributes` gives it `merge=union`, so two PRs that each add a bullet merge without
a conflict, and union keeps both sides' lines, which is only safe for that shape. When a claim gets
a row, delete its bullet.

- **A quiet machine.** Every timing in benchmarks.md comes from a shared VM or CI. B1–B3 and R1–R3 on a
  developer laptop, with nothing else running, are still to do.
- **What each build choice buys.** The desktop workspace split, `ring` instead of aws-lc, one
  version per crate, minimal features, the `dev` profile's debuginfo settings, the linkers,
  doctests off and the single `e2e` binary each have a "why" in the README but no before/after
  row.
- **sccache across worktrees.** No cold-vs-shared measurement yet.
- **The desktop test build per worktree.** `cd desktop && cargo test --no-run` doesn't link on
  `cloud-4` (no `libxkbcommon`), so `desktop/target/` after tests has no row beside S5.
- **Against golang-build.** No row compares `reseetz loadgen` with golang-build's `cmd/loadgen` on the
  same host.
- **Library hot paths.** `reseetz-core`'s rate limiter, kv store, id generators and stats have no
  microbenchmarks.
- **The tunnel.** No throughput or latency row for raw or multiplexed mode.
- **The one-second path end to end.** Webhook delivery from a push to a receiver, and the time to
  post a check run, have no row: K4 only reads. Until they do, the research doc gives no
  push-to-green number for the webhook option.
- **libtest against nextest on many tiny tests.** A suite of hundreds of sub-millisecond tests on a
  busy host, where #147 reports libtest about 2x faster than nextest: no row here; B10 and B11
  cover only reseetz's own suite.
- **The cranelift backend** for test builds: needs a nightly toolchain; not tried.
- **The wild linker**, **sccache across CI runners**, **an `ssh-keygen -Y verify` attestation**
  (not installed on `cloud-4b`), **nextest archives sharded across runners**, and **a split
  `reseetz` app crate**: no row yet.
- **The local CI rows on a quiet machine**: L1–L13 come from a shared VM.
- **Clean builds with dev `codegen-units = 16`.** B8 covers an edit only. Against cargo's real default,
  a clean build differs only in the workspace's own crates; nobody has timed it.
- **The Playwright cache in web `e2e`.** Before: the browser install plus apt, 19.5 s median (4 PR
  runs on main's code, 19–22 s: `steps.py e2e Playwright --workflow web.yml --sha 17d5e28 eab266a
  d411403 b99d280`). After (#142: browser from the cache, apt only for a missing library): one
  run so far, 13 s, of which 6 s is the `install-deps --dry-run` check. Measure 3 main pushes
  that hit the cache.
- **`web.yml` wall time on PRs without the browser tests.** C2 was measured while PRs still ran them.
  C22 is `ci.yml`'s.
- **Bazel on BuildBuddy's machines.** `bazel test --config=rbe --config=clippy //...` after editing one
  crate, and with nothing changed, next to the Cargo `test` and `lint` jobs.
- **A whole pull request run in the VM pool.** C21 has the jobs' commands only. Push to green on the
  pool, beside C22, needs a run with real runners.
- **The workspace-crate cache on GitHub's runners.** L15 measures it locally. The `test` and
  `lint` jobs' compile with and without it on PRs, and its entry's restore time and size, need a
  few main pushes that save an entry first. L16 says how rarely a PR lands in L15's good case.
- **The `test` job without the release-script tests on GitHub.** L18 measures it locally; the PR
  `test` job's time before and after #152, on `gha`, needs PR runs made after it merges.
