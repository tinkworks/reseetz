# reseetz

Proves what a model said: a proxy between an agent and its model provider that keeps verifiable receipts.

This repository started as the rust-build template and has no reseetz code yet. The rules below are the
template's; the sections after them are the project's.

## Purpose

A local proxy and library in the path of every agentic operation. waaagh sends model traffic through it;
mek's CLI and MCP server use it; mek's server verifies that reseetz was in the pipe and used properly.
It keeps two kinds of receipt:

- The client signs the captured context with the user's key at capture time (tamper evidence, who
  submitted it).
- A proof that the response came from the provider's server without the provider's help (zkTLS or
  TLSNotary style: MPC-TLS or a notary). It reveals neither the API key nor redacted parts.

It works with erk (tinkworks/erk): redaction happens before anything is uploaded, and proofs must survive
redaction (selective disclosure). Receipts are versioned, small and verifiable offline by a CLI and by
mek's server.

## Properties that must never break

- The API key never leaves the machine, is never written to a receipt or a log, and is never revealed by
  a proof.
- A receipt that verifies was not altered after capture: any change to a signed byte fails verification.
- A verifier never accepts a receipt it cannot fully check. Unknown version, unknown field that matters,
  or a missing proof is a failure, never a pass.
- The proxy passes requests and responses through unchanged. Capture must not alter what the agent or the
  provider sees.
- Redaction (selective disclosure) cannot be used to forge: a redacted receipt verifies only if the
  hidden parts were committed to before they were hidden.
- Verification is offline and deterministic: no network, no clock except a time the receipt carries.
- Parsers of receipts and of provider traffic take untrusted input: they never panic and have fuzz targets.

## Next

1. Pass-through proxy for the Anthropic API with signed receipts.
2. Receipt format and offline verifier.
3. Provider proofs: research and prototype.
4. Selective disclosure with erk's redactions.
5. Integration in waaagh, mek's CLI and MCP, and mek's server check.
6. Verification: fuzzing, tear, TLA+ and Lean of the receipt protocol.

Template parts kept for now and to be cut when the work shows they are not needed: `reseetz-server`,
`reseetz-db`, `reseetz-jobs` (the server's database and job parts cannot be stripped by script yet; see
docs/template.md), and the `bazel` and `fuzz` components (wanted). The template's own files (docs/template.md
step 4) are deleted.

## Working rules

- Work on a branch and open a pull request: it squash-merges once the `ci` check is green and
  the review has no blocking finding. Never push to `main`.
- New dependencies go in root `[workspace.dependencies]` with `default-features = false` and only
  the features used; crates reference them with `{ workspace = true }`. Never add a crate that
  pulls `aws-lc-rs`/`aws-lc-sys` — TLS stays on `ring` (`cargo tree -i aws-lc-rs` must fail).
- One version of every crate (`deny.toml`, CI `static` job). If a bump would duplicate a crate a
  framework also uses (`tokio-tungstenite` under axum), match the framework's version, bump both
  together, and add a Dependabot `ignore`. A `skip` in `deny.toml` only for duplicates we can't
  control, with a reason.
- User-visible changes add a fragment, `changelog.d/<slug>.<kind>.md` (kinds and format in
  `changelog.d/README.md`); never edit `CHANGELOG.md` directly. The `Changelog` check fails a PR
  that changes shipped code without one, unless labeled `no-changelog`. `make release
  VERSION=X.Y.Z` folds them in and opens the release PR; merging it publishes.
- Time goes through `reseetz_core::clock::Clock`, sleeps in retry through `Sleeper`: tests use fakes,
  never real waits. Clippy checks it (`clippy.toml`).
- Tests that need real threads, sockets or processes follow `docs/timing-tests.md`: wait on the
  event (`reseetz_core::wait::until`) with wall time only as a generous cap, never assert absolute
  wall time unless timing is the feature. A failure only under load: first ask whether the code
  assumes prompt scheduling. Retries stay off; `make stress` reproduces load flakes.
- A new operation is a `METHODS` entry in `reseetz-server/src/methods.rs` first (name, help, `Safety`,
  params, handler); `/api/methods`, `/api/call/{name}`, `reseetz call` and
  `reseetz mcp` pick it up with no front code.
- The e2e table walk calls every `METHODS` entry through every front. An entry with required
  params adds an exceptions-only row to `apps/reseetz/tests/table-walk/fixtures.json`; a known failure
  goes in `baseline.json` with a reason.
- Keep integration tests in `apps/reseetz/tests/e2e.rs` (one binary). Prefer unit tests in-module.
- Parsers, codecs and state machines get tear property or model tests (`props`/`model` modules,
  fake clock only); a bug they find gets a named regression test (docs/development.md).
  TLA+, loom, Kani: docs/verification.md.
- Data-layer behavior is checked against the real server, not only the fake: write the test once
  as `*_on_test_backend`, opening its store through `test_database()` (the fake; with feature
  `postgres`, pgmem or a throwaway Postgres database when `RESEETZ_TEST_DATABASE_URL` is set); CI's
  `integration` job runs it on every supported Postgres major. Passing on the fake but failing on
  Postgres is a bug; a check skipped for a gap in the fake or pgmem cites its issue.
- Doctests are disabled.
- Tests leave nothing behind and read nothing from the host. Files go in an
  `reseetz_testkit::Scratch` (removed on drop, on panic too; `Scratch::short` for Unix sockets), never
  a hand-made temp dir (clippy disallows `std::env::temp_dir`) or a trailing `remove_dir_all`.
  A stand-in script ends in `exec`; a child that may start its own uses
  `reseetz_testkit::spawn_group` (group killed on drop). CI runs tests under `scripts/leak-check.sh`,
  which fails on a leftover `reseetz-test-*` dir or process.
- Platform code: gate the glue, never the logic. Logic builds on every host so Linux CI tests
  it; only thin FFI/OS glue sits behind `cfg`, with a stub elsewhere that returns a typed
  `Unavailable` error (pattern: `reseetz_tls::keyfile`). A platform-only crate gates itself with
  `#![cfg(target_os = "…")]`; callers depend on it under `[target.'cfg(…)'.dependencies]`. Run
  `scripts/cross-clippy.sh <target>` when you touch `cfg`-gated code.
- Sizes from outside (network, files, CLI) use checked math (`usize` is 32 bits on some
  targets): a module that parses them sets `#![deny(clippy::arithmetic_side_effects)]` and
  uses `checked_*`/`try_from`; the `i686` workflow tests on 32 bits.
- Line coverage has a floor (`COVERAGE_FLOOR`, `make coverage`): raise it, never lower it.
- No `unsafe` outside the boundary crates ("Unsafe boundaries" below); the workspace forbids it.

## Layout

Parallel PRs conflict on shared append points and long lines, not on code. Shape files so two
changes touch different lines:

- One item per line, sorted where order doesn't matter (dependency lists, `mod` lines, enum
  variants, table rows). Don't grow a line that lists many items; give each its own line.
- No length-typed arrays (`[T; N]`) for registries: adding an entry shouldn't edit the length.
- A new entry goes in its own file where the tool allows it: changelog fragments in `changelog.d/`,
  migrations in `crates/reseetz-db/migrations/`, a subcommand in `apps/reseetz/src/cmd/`.
- Tables that mirror code are checked against it: the README's command and route tables
  (e2e `readme_command_table_matches_the_cli`, `readme_route_table_matches_the_router`).
- `merge=union` (`.gitattributes`) only for files of independent bullets whose order doesn't
  matter (`docs/benchmarks-pending.md`); never for anything with structure.

## Benchmarks and public docs

- `docs/benchmarks.md` is the one source of numbers. Each row: our value, the comparison tool's
  value where one exists, the date, the machine and the command that reproduces it. The README
  and other docs only quote rows from it, linking the row id.
- Compare like with like: same host, same day, both cold or both warm, median of at least 3
  runs. Name the tool (`hyperfine`, `reseetz loadgen`, a script). A number from a shared or CI machine
  is labeled so.
- A change that moves a published number updates its row in the same PR. A performance PR with no
  row adds one, or says why the win isn't user-visible.
- Never publish an estimate or a number from memory: an unmeasured claim is a bullet in
  `docs/benchmarks-pending.md` until it is.
- Lead with what a user feels and link to the mechanism; state limits plainly.
- `cargo t` checks that every measured row has a date, a machine and a command, and that the
  README's row links resolve.

## CI

PRs get fast, change-scoped feedback; main is checked after the merge, with coalesced runs.
Require only the `ci` job. Main red: read the run summary's merge range, then bisect with
`scripts/ci/dispatch.sh ci <job> <sha>` and fix forward (docs/ci.md).

## Build & validate

```bash
cargo c                      # check --all-targets
cargo t                      # nextest run (or: cargo test)
make coverage                # line coverage; fails below the floor
make stress                  # tests under a CPU/fork burner, oversubscribed (ARGS="-p crate")
cargo lint                   # clippy --all-targets -D warnings
cargo fmt --all
cargo deny check             # dependency policy (cargo binstall cargo-deny)
scripts/cross-clippy.sh x86_64-pc-windows-msvc   # lint another target's cfg arms (also aarch64-apple-darwin)
scripts/check-unsafe.sh      # unsafe only in listed boundary crates, with SAFETY lints
scripts/ci/repo-rules.sh origin/main   # repo-rules.toml
# Postgres/Valkey integration (`*_on_test_backend` run on pgmem with feature `postgres`, else the
# fakes; the rest skip unless RESEETZ_TEST_DATABASE_URL, RESEETZ_TEST_DATABASE_TLS_URL + RESEETZ_PG_CA,
# RESEETZ_TEST_VALKEY_URL are set; CI's `integration` job sets them, once per supported Postgres major):
cargo nextest run -p reseetz --features postgres,valkey --test e2e -E 'test(/postgres|valkey|on_test_backend/)'
```

After any change: `cargo c && cargo lint && cargo t`. Before pushing: `scripts/prepush.sh`.

## Unsafe boundaries

The only crates allowed to use `unsafe` are the `allow` entries of the rule `unsafe` in
`repo-rules.toml`. Each must set the boundary lints (`// SAFETY:` on every block) and run its tests
under Miri. `scripts/check-unsafe.sh` checks the list and the lints.
Keep them thin: logic stays in safe crates. None yet; to add one, follow `docs/unsafe-boundaries.md`.

## Map

- `crates/reseetz-core` — clock, idgen, random, retry, circuitbreaker, ratelimit, kv, eventbus, paginator, stats, wait.
- `crates/reseetz-tokens` — HS256 tokens.
- `crates/reseetz-attest` — pre-push attestations: tree key, signed statement, signer allowlist, verify; the `reseetz-attest` binary (docs/attest.md).
- `crates/reseetz-testkit` — test support (dev-dependency only): `Scratch` directories removed on drop.
- `crates/reseetz-classify` — CI change classifier (the path rules of `ci/paths.txt`, which `prepush.sh` runs through its `needs` command), per-job inputs, audit of files tests read (`ci/runtime-reads.txt`), and of an strace log of a test run (`trace.rs`, `reads.yml` on main).
- `crates/reseetz-tls` — rustls (ring) server/client configs, self-signed certs, key file permissions (`keyfile`: the `cfg`-gating example).
- `crates/reseetz-receipt` — receipt format v1 (docs/receipt.md): build, strictly parse and verify signed receipts, per-part commitments; `check`: check receipts, a local check's signed result for CI to reuse (docs/check-receipt.md); `attach`: the signed binding of receipts to one commit (docs/attachment.md).
- `crates/reseetz-server` — axum router (`api.rs`), capability table (`methods.rs`) and its MCP front (`mcp.rs`), serve loop (`serve.rs`), Messages API pass-through proxy (`proxy.rs`), capture-time receipt signing (`signing.rs`), state/probes, traffic recorder, `UserStore`.
- `crates/reseetz-db` — Postgres pool + TLS (`pg.rs`, feature `postgres`), golang-migrate-compatible migrations (`migrate.rs`, files in `crates/reseetz-db/migrations`), `ValkeyCache` (`valkey.rs`, feature `valkey`). Features on `apps/reseetz`: `postgres`, `valkey`, `full`.
- `crates/reseetz-jobs` — background jobs: `Store` trait with `MemStore` (`mem.rs`) and `PgStore` (`pg.rs`, feature `postgres`), `Runner` (`runner.rs`), `/metrics` families (`metrics.rs`), the `Store` contract suite (`conformance.rs`, feature `conformance`; e2e runs it against Postgres).
- `crates/reseetz-client` — `HttpClient` (custom TCP+TLS connector, ALPN h2), `ws`, `loadgen`.
- `apps/reseetz` — CLI; one module per subcommand under `src/cmd/`.
- `scripts/template/strip.py` — drops optional components (`--list`); their lines carry `strip:<component>` markers or are edits in `strip.py`, and `strip-check.sh` fails on a leftover (docs/strip.md).
- `scripts/prepush.sh` — the pre-push gate: CI's commands for what changed (hook: `make hooks`).
- `fuzz/` — cargo-fuzz targets for the network parsers: own workspace, pinned nightly (docs/fuzzing.md).
