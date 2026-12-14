# Changelog

User-visible changes, in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) format.
Don't edit this file: add a fragment in [changelog.d/](changelog.d/README.md).
`scripts/release/release.sh X.Y.Z` folds the fragments and anything still under `## [Unreleased]`
into the release's heading.

## [Unreleased]

### Added

- Property and model tests with tear (`tear-pbt`): tunnel path codec, pagination cursors and page
  walks, allowlist rules against a reference, retry delays, token tampering, and models of the
  circuit breaker and rate limiter under a fake clock. PR CI runs them at a fixed seed; a nightly
  workflow and `make props` at a random seed with 50,000 cases.
- Lint baseline: clippy `pedantic` with named, reasoned allows; `#[allow]` without a reason is
  denied (use `#[expect(.., reason = "..")]`); rustdoc lints, and CI builds the docs with
  `-D warnings`; `clippy.toml` disallows `std::thread::sleep` and `Command::new` without a
  reasoned `expect`.
- CI `features` job: every feature of every crate checked on its own (cargo-hack); `deny` job
  also fails on unused dependencies (cargo-shear).
- MSRV policy (docs/development.md#msrv): `rust-version` follows the pinned toolchain, and a test
  fails when `rust-version`, the toolchain and `clippy.toml`'s `msrv` disagree.
- nextest test groups for the heavy e2e tests; `scripts/ci/flaky.sh` warns on any test that
  passed only on retry, should a retry ever be configured (CI's profile has none).
- Daily `Audit` workflow: RustSec advisories against the root and desktop lockfiles and
  `bun audit` for web/, reported in one issue that closes itself when clean.
- Dependabot covers web/ (bun), desktop/ (cargo) and `rust-toolchain.toml`, each with an explicit
  cooldown.
- CONTRIBUTING.md, issue forms (bug, feature; security reports go to SECURITY.md) and a PR
  template.
- `scripts/lint.sh` (`make lint-scripts`, CI job `scripts`): actionlint, shellcheck, typos
  (US English) and zizmor over workflows, scripts and docs.
- Data-layer tests run on the in-memory fakes by default and, with `RESEETZ_TEST_DATABASE_URL` set,
  on a throwaway database each (`reseetz_db::testdb`). CI's `integration` job runs them on every
  supported Postgres major (15, 16, 17, 18).
- `docker-compose.yml` at the repository root (Postgres 17, Valkey 8, an OpenTelemetry collector
  and the API), the stack `reseetz devup` drives; `reseetz devup env` matches its ports and credentials.
  The README lists every `reseetz` command.
- `reseetz mcp`: an MCP server over stdio with one tool per capability-table method. Tool annotations
  come from each method's safety class, and results carry the full JSON as text (plus
  `structuredContent` on protocol revision 2025-06-18).
- `cargo binstall` metadata on `reseetz`: `cargo binstall --git https://github.com/tinkworks/reseetz reseetz`
  installs the prebuilt release binary for Linux, macOS or Windows instead of compiling it.
- Table walk (e2e test): every capability-table method is called through HTTP `/api/call`,
  `reseetz mcp` and `reseetz call`, and judged against `apps/reseetz/tests/table-walk/baseline.json`. A new
  method that needs parameters and has no entry in `fixtures.json` fails it as a gap. Each run
  writes `report.json` and `report.md` to `target/tmp/table-walk/<commit>/`.
- Background jobs metrics: with `reseetz serve --jobs`, `/metrics` reports jobs enqueued, completed,
  failed and discarded by kind, run time by kind, and jobs by state.
- The Postgres job store is tested against the same contract as the in-memory one (concurrent
  claims, uniqueness, retries, rescue, periodic jobs, LISTEN wakeups, transactional enqueue) in
  the CI `integration` job.
- `make stress` and a weekly `stress` workflow run the tests on an overloaded host on purpose
  (one-process libtest at 16 × cores threads and nextest at 4 × cores, under a CPU and fork
  burner), so load flakes show up there first. `docs/timing-tests.md` has the rules for tests
  that use real threads, sockets or processes.
- `reseetz_core::wait::until` / `until_blocking`: wait for a condition with a deadline measured by a
  `Clock`, failing with the name of what was awaited.
- CI `semver` job: once a crate is on crates.io, a PR that breaks its public API fails
  (`cargo semver-checks`). Label the PR `breaking-change` for an intended break.

### Changed

- License: `MIT OR Apache-2.0` (was MIT), with `LICENSE-MIT` and `LICENSE-APACHE` in every crate
  and release archive.
- Every CI tool is pinned in `ci/tools.txt`, read by CI, `make tools` and `scripts/lint.sh`;
  `make tools` no longer pipes a script from cargo-binstall's `main` branch into bash.
- CI: main's runs are coalesced instead of cancelled (one run covers every merge since the last
  finished run, and its summary lists them); any job of `ci`, `web` or `miri` runs alone at any
  commit through "Run workflow" or `scripts/ci/dispatch.sh` (docs/ci.md). Docs- and web-only PRs
  skip the Rust steps with every check green; a final `ci` job is the one check to require;
  `merge_group` is supported; caches no longer save on failure or from dispatched runs.
- CI's nextest profile no longer retries failed tests: a retry hid tests that fail under load.
  The tunnel tests now fail by name when connections stay open, instead of returning after a
  fixed number of polls.
- `reseetz tunnel`: a stream path whose escape has a sign (`%+F`) is rejected instead of decoded.
- Jobs still running when the shutdown grace period ends are put back as available with that
  attempt refunded, instead of staying `running` until the hourly rescue.
- The desktop app reads the traffic table through the capability table
  (`POST /api/call/admin.traffic`) instead of its own REST route.
- `reseetz cert` on Windows now prints a warning that it could not restrict access to `key.pem`, where
  it used to skip that step silently.
- `--key` and `--client-key` log a warning when the private key file is readable by group or
  others (like ssh); on hosts without file modes they stay quiet.
- Releases go through a PR: `make release VERSION=X.Y.Z` opens it, and merging it builds,
  publishes and only then tags `vX.Y.Z`. A release that fails partway finishes with "Re-run failed
  jobs".
- The release PR runs the whole release build as a dry run (every target built, packaged and
  smoke-tested from its archive), so a broken target fails before the merge, not after the tag.
  Other PRs that touch only `Cargo.toml` skip the release workflow in seconds.

### Fixed

- Circuit breaker: a half-open probe whose call was cancelled (a timeout, a dropped request) kept
  the probe slot forever, so the breaker rejected every later call.
- Rate limiter: a negative rate drained the bucket below zero; it now never refills.
- Tunnel allowlist: an exact IPv4 rule now allows its IPv4-mapped IPv6 form (`::ffff:a.b.c.d`), as
  the equivalent `/32` rule already did.
- Retry backoff, rate-limit waits and `parse_duration` no longer panic on delays past
  `Duration`'s range (a job with many attempts, a tiny or NaN rate); they cap at `max_delay`,
  saturate, or return `None`.
