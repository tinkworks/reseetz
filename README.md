# reseetz

A Rust rewrite of [golang-build](https://github.com/kaeawc/golang-build): the same server, client
tooling and building blocks, plus TLS everywhere, HTTP/2, a TLS tunnel, and a
[Rune](https://github.com/anomalyco/rune) desktop app. The whole thing is set up for a fast
edit → check → test loop, locally and in CI. After a one-line edit, `cargo c` takes 0.81 s
([B2](docs/benchmarks.md#build-loop)) and every test runs in 2.73 s
([B3](docs/benchmarks.md#build-loop)) on a 4-vCPU cloud VM. Every number in this README comes
from a dated row in [docs/benchmarks.md](docs/benchmarks.md).

It is also a template: [docs/template.md](docs/template.md) renames it to your project in one
command (`scripts/template/init.py`) and lists the settings, secrets and parts to delete.

## Layout

| Path | What |
| --- | --- |
| `crates/reseetz-core` | Dependency-light building blocks: `Clock` (+ `Fake`), id generators, PCG random, retry with backoff + jitter, circuit breaker, token-bucket rate limiter, sharded TTL kv store, sync/async event bus, cursor pagination, latency stats, waits with a clock deadline. |
| `crates/reseetz-tokens` | HS256 JWT-compatible tokens on `ring` (alg pinned, exp/nbf with leeway, clock-injected). |
| `crates/reseetz-attest` | Pre-push attestations: the gate signs (tree key, checks, tools, result) with Ed25519 on `ring`, PR CI verifies against a committed signer allowlist ([docs/attest.md](docs/attest.md)). |
| `crates/reseetz-tls` | rustls configs on the `ring` provider: server (optional mTLS), client (webpki roots / custom CA / insecure), self-signed dev certs. |
| `crates/reseetz-server` | axum app + hyper-util serve loop: HTTP/1.1 and HTTP/2 (ALPN under TLS, h2c in plaintext), WebSockets (incl. RFC 8441 over h2), request ids, traffic stats, health/readiness probes, graceful drain. |
| `crates/reseetz-db` | Storage backends behind features: Postgres (`postgres`: tokio-postgres + deadpool, TLS through rustls/ring) with golang-migrate-compatible migrations from `crates/reseetz-db/migrations`, and a Valkey cache (`valkey`). |
| `crates/reseetz-jobs` | Background jobs (River's shape): retries with backoff, scheduling, priority, uniqueness, periodic jobs, rescue, graceful drain. Postgres (`FOR UPDATE SKIP LOCKED` claims, `LISTEN/NOTIFY` wakeups, transactional enqueue) or in-memory. |
| `crates/reseetz-client` | Pooled HTTP/1.1 + HTTP/2 client whose connector does TCP + rustls itself, WebSocket client (`ws://`/`wss://`), load-generation engine with live snapshots. |
| `crates/reseetz-tunnel` | stunnel-style TLS tunnel: server terminates TLS → TCP upstream; client accepts TCP → TLS to the server. HTTP/2 multiplexing (one TLS connection, an extended-CONNECT stream per TCP connection) with fallback to 1:1, per-stream targets checked against an allowlist, SNI routing, idle timeouts/keepalives, mTLS in every mode, `reseetz_tunnel_*` metrics. <!-- strip:tunnel --> |
| `crates/reseetz-web` | Serves the web UI from inside the binary (feature `web`): precompressed `.br`/`.gz`, SHA-256 ETags, immutable hashed assets, SPA fallback, CSP. <!-- strip:web --> |
| `web/` | The web UI: TypeScript SPA (bun, Vite 8, React 19, TanStack Router + Query, Tailwind 4, shadcn/ui on Radix). Types come from the Rust DTOs via ts-rs. <!-- strip:web --> |
| `apps/reseetz` | The `reseetz` CLI: `serve`, `get`, `ws`, `loadgen`, `tunnel server|client`, `cert`, `token issue|verify`, `env`. |
| `desktop/` | Rune desktop control panel (its own workspace): health + HTTP version, per-route traffic, 5 s load test, WebSocket ping, embedded server. <!-- strip:desktop --> |

A project that needs only some of this starts from a stripped copy:
`scripts/template/strip.py --drop <component>,...` removes components (`--list` names them) and
everything that refers to them, from workspace members to CI jobs and these docs
([docs/strip.md](docs/strip.md)).

## Install

Each release attaches a prebuilt `reseetz` for Linux (glibc and static musl, x86_64 and aarch64), macOS
(Apple silicon and Intel) and Windows (x86_64). [cargo-binstall](https://github.com/cargo-bins/cargo-binstall)
downloads the one for your machine instead of compiling:

```bash
cargo binstall --git https://github.com/tinkworks/reseetz reseetz   # reads the metadata from this repo
cargo binstall reseetz                                               # once `reseetz` is on crates.io
```

The `[package.metadata.binstall]` block in `apps/reseetz/Cargo.toml` points at the release archives,
and every release run checks it against them (`scripts/release/check-binstall.sh`). No release has
been published yet, so these commands work from the first release on. Until then, build from
source with `cargo install --path apps/reseetz`.

## Quick start

```bash
cargo run -p reseetz -- serve                                  # http://127.0.0.1:8080 (h1 + h2c)
cargo run -p reseetz -- serve --addr 127.0.0.1:8443 --self-signed   # https, h2 via ALPN
cargo run -p reseetz -- get -k -i https://127.0.0.1:8443/api/info    # → HTTP/2.0
cargo run -p reseetz -- ws -k wss://127.0.0.1:8443/ws hello
cargo run -p reseetz -- loadgen -c 32 -d 10s http://127.0.0.1:8080/healthz
cargo run -p reseetz -- cert --out certs                       # cert.pem + key.pem for localhost
cargo run -p reseetz -- tunnel server --listen :9443 --upstream 127.0.0.1:8080 --cert certs/cert.pem --key certs/key.pem
cargo run -p reseetz -- tunnel client --listen 127.0.0.1:9000 --remote 127.0.0.1:9443 --ca certs/cert.pem
cd desktop && cargo run                                   # desktop app (starts an embedded server)
cd desktop && cargo run -- --snap panel.png --scene demo  # render it headless
```

### Commands

`reseetz --help` lists them; `reseetz <command> --help` gives the flags.

| Command | |
| --- | --- |
| `reseetz serve` | the API server (`--database-url`, `--valkey-url`, `--migrate`, `--jobs`) |
| `reseetz get`, `reseetz ws`, `reseetz loadgen` | HTTP/1.1 + HTTP/2 client, WebSocket client, load generator |
| `reseetz call`, `reseetz mcp` | the capability table from the command line, or as an MCP server over stdio |
| `reseetz token`, `reseetz cert`, `reseetz env` | HS256 tokens, self-signed certificates, `.env` presets |
| `reseetz tunnel server\|client` | the TLS tunnel <!-- strip:tunnel --> |
| `reseetz migrate status\|up\|up-one\|down\|force\|list` | schema migrations (`--fake` needs no database) |
| `reseetz jobs ping\|counts\|work` | enqueue, count and run background jobs |
| `reseetz admin users\|health\|traffic\|status` | inspect a running server over its API (`--url`, `--json`) |
| `reseetz devup up\|down\|ps\|logs\|restart\|env` | the local stack in [docker-compose.yml](docker-compose.yml): Postgres 17, Valkey 8, an OTel collector and the API |
| `reseetz scaffold crate\|command\|handler <name>` | generate a new crate, subcommand or handler (`--dry-run`; never overwrites) |
| `reseetz inspect --scenario steady\|bursty\|noisy` | the event bus under load, as a streaming report |

```bash
cargo run -p reseetz -- devup up postgres valkey && eval "$(cargo run -q -p reseetz -- devup env)"
cargo run -p reseetz --features full -- serve --migrate --jobs
cargo run -p reseetz -- admin status                           # liveness, readiness, protocol, uptime
```

The [devup workflow](.github/workflows/devup.yml) starts the whole stack on a CI runner whenever
it changes, then checks the API with `reseetz admin status|health|users|traffic`.

<!-- strip:tunnel begin -->
### Tunnel

Each client connection is one TLS connection (raw mode) unless the client names a `--target`.
Then one TLS + HTTP/2 connection carries every forwarded connection as its own stream (RFC 8441
extended CONNECT, `:protocol reseetz-tunnel`, path `/tcp/{host}/{port}`). The server dials a target only
if `--upstream`, the SNI route's upstream or an `--allow` rule permits it. CIDR rules are checked
against the resolved addresses. A client whose server can't multiplex falls back to raw mode, and
raw clients work against multiplexing servers.

```bash
# Server: default upstream, extra allowed targets, a second service by SNI with its own cert.
reseetz tunnel server --listen :9443 --cert certs/cert.pem --key certs/key.pem \
  --upstream 127.0.0.1:8080 --allow 10.0.0.0/8:5432 --allow cache.internal:6379-6380 \
  --route admin.example=127.0.0.1:9090,cert=admin.pem,key=admin-key.pem \
  --idle-timeout 10m --keepalive 30s --metrics-addr 127.0.0.1:9100
# Client: several local ports over one multiplexed connection.
reseetz tunnel client --remote tunnel.example:9443 --ca certs/cert.pem \
  --listen 127.0.0.1:5432 --target 10.0.0.5:5432 --forward 127.0.0.1:6379=cache.internal:6379
```

Add `--client-ca ca.pem` on the server and `--client-cert/--client-key` on the client for mTLS.
It applies to every mode and route. `--metrics-addr` serves `reseetz_tunnel_connections`,
`_connections_active`, `_streams`, `_denied`, `_failures`, `_idle_closed` and `_bytes`.
The server also accepts a classic HTTP/2 CONNECT whose authority is the target.

<!-- strip:tunnel end -->
<!-- strip:web begin -->
### Web UI

`web/` is a React SPA (dashboard, users, tokens, admin, WebSocket console) that `reseetz serve`
embeds when built with `--features web` (included in `full`). It needs [bun](https://bun.sh)
1.4.5. Nothing else in the build does.

```bash
make serve-web    # bun build → web/dist, then reseetz serve --features web on :8080
make serve        # dev loop, terminal 1: reseetz on :8080
make web-dev      # dev loop, terminal 2: Vite on :5173 (HMR), proxying /api, /healthz, /readyz, /ws
make web-test     # lint (+ type-aware), typecheck, bun:test with the coverage gate, knip, build
make web-e2e      # Playwright + axe against the real binary
make types        # regenerate web/src/api/gen from the Rust DTOs (CI fails on drift)
```

- **Caching:** hashed `/assets/*` are `immutable`. `index.html` is `no-cache`, so a redeploy
  shows on the next navigation.
- **Status codes:** a missing asset is a 404, never HTML, and unknown `/api/*` paths keep the
  JSON 404 envelope.
- **CSP:** HTML is served with `default-src 'self'`. `style-src` allows `'unsafe-inline'`,
  because Radix's scroll lock injects a `<style>` when a dialog opens. The e2e suite proves it
  and fails if Radix stops needing it.
- **Removing the UI:** `scripts/template/strip.py --drop web` removes it and everything that
  refers to it ([docs/strip.md](docs/strip.md)).

<!-- strip:web end -->
### Postgres and Valkey

Off by default. Build with `--features postgres`, `valkey`, or `full` (everything: `otel`,
`postgres`, `valkey`, `web`; what releases and the Docker image ship).

```bash
export DATABASE_URL='postgres://user:pass@localhost:5432/app?sslmode=disable'
export VALKEY_URL='redis://localhost:6379'
cargo run -p reseetz --features postgres -- migrate status   # also: up, up-one, down, force <v|none>
cargo run -p reseetz --features full -- serve --migrate      # apply pending migrations, then serve
```

- `DATABASE_URL` (`--database-url`) moves users and jobs into Postgres; `sslmode` is `disable`,
  `prefer` (default) or `require`, verified against webpki roots plus the PEM file in `RESEETZ_PG_CA`.
- `VALKEY_URL` (`--valkey-url`) moves the response cache into Valkey (`rediss://` for TLS).
- `--migrate` (`RESEETZ_MIGRATE_ON_BOOT`) applies pending migrations at boot. Migrations share
  golang-migrate's `schema_migrations` table and advisory lock, so the Go and Rust tools can
  migrate the same database.
- Data-layer tests (`*_on_test_backend`) run on the in-memory fakes by default; with
  `RESEETZ_TEST_DATABASE_URL` set each gets a throwaway database (`reseetz_test_<pid>_<n>`, dropped
  `WITH (FORCE)` when it ends; the role needs `CREATEDB`). The other integration tests run when
  `RESEETZ_TEST_DATABASE_URL`, `RESEETZ_TEST_DATABASE_TLS_URL` (+ `RESEETZ_PG_CA`) and `RESEETZ_TEST_VALKEY_URL` are
  set, and skip otherwise:
  `cargo nextest run -p reseetz --features postgres,valkey --test e2e -E 'test(/postgres|valkey|on_test_backend/)'`.

### Background jobs

`reseetz serve --jobs` (`RESEETZ_JOBS`) runs job workers in the server process; `reseetz jobs work` runs them on
their own. With `--database-url` jobs live in Postgres (table `reseetz_job`, from the migrations) and
any number of processes share the queue; without it they live in memory and die with the process.

```bash
cargo run -p reseetz --features postgres -- jobs ping hello      # enqueue (deduped per message per minute)
cargo run -p reseetz --features postgres -- jobs counts          # jobs by state
cargo run -p reseetz --features postgres -- jobs work --heartbeat 1m
```

- Delivery is at-least-once: a worker can run a job twice (after a crash or a rescue), so workers
  must be idempotent.
- A failed attempt retries with exponential backoff (1 s, growing ×4 to an hour, 25 attempts),
  then the job is discarded. A job that runs longer than an hour is assumed dead and rescued.
- On shutdown, running jobs get 30 s to finish. Jobs still running after that are cancelled and
  put back as available with that attempt refunded, so the next worker starts them at once.
- With `--jobs`, `/metrics` adds `reseetz_jobs_enqueued_total`, `reseetz_jobs_completed_total`,
  `reseetz_jobs_failed_total` (every failed attempt) and `reseetz_jobs_discarded_total` by `kind`,
  `reseetz_jobs_run_duration_seconds` by `kind`, and `reseetz_jobs_depth` by `state` (refreshed every
  second; `available` includes scheduled and retrying jobs).
- `MemStore` and `PgStore` pass the same contract suite (`reseetz_jobs::conformance`); the integration
  job runs it against Postgres. Design notes: [docs/research/job-queue.md](docs/research/job-queue.md).

### API

| Route | |
| --- | --- |
| `GET /healthz` | liveness (store ping cached 5 s), `cache-control: no-store` |
| `GET /readyz` | readiness: all probes; 503 once shutdown starts so load balancers drain |
| `GET /api/info` | negotiated HTTP version, peer address, uptime |
| `GET /api/users?pageSize=&cursor=` | cursor-paginated, cached 30 s (`x-cache: hit|miss`) |
| `POST /api/users` | `{"name": ...}`; invalidates the cache |
| `POST /api/token`, `GET /api/me` | issue / verify HS256 bearer tokens |
| `GET /api/admin/traffic` | per-route counts and latency, keyed by matched route |
| `GET /api/admin/healthchecks` | probe results with latency |
| `GET /api/methods` | the capability table: each method's name, safety class and params |
| `POST /api/call/{name}` | call a table method with a JSON params object (`Content-Type: application/json`) |
| `/ws` | WebSocket echo (HTTP/1.1 upgrade or HTTP/2 extended CONNECT) |
| `GET /metrics` | Prometheus text: request counts and latency per route (and job counters with `--jobs`) |

Errors use one envelope: `{"error": {"code": "...", "message": "..."}}`.

## The fast loop

```bash
cargo c        # alias: check --all-targets — no codegen, no link
cargo t        # alias: nextest run
cargo lint     # alias: clippy --all-targets -D warnings
bacon          # re-check on save (t: tests, c: clippy, d: desktop)
scripts/prepush.sh  # before pushing: CI's commands for what you changed, fastest first
make hooks     # run scripts/prepush.sh as the pre-push hook (skip once: git push --no-verify)
make ci        # scripts/prepush.sh --all: every step, whatever changed
make tools     # cargo-binstall → nextest, bacon, sccache (prebuilt binaries)
scripts/cloud-env-setup.sh    # fresh VM or agent: toolchain + CI's tools, warm caches
make worktree NAME=my-branch  # new worktree beside this checkout (docs/development.md)
```

`scripts/prepush.sh` looks at what differs from `origin/main` (commits since the merge-base,
uncommitted and untracked files) and runs only the CI commands that change can break: formatting
and the unsafe-boundary check, then `cargo shear`, clippy (default and `--all-features`), docs and
tests, plus `cargo deny` when a manifest, `Cargo.lock` or `deny.toml` changed. Tests also run for
the files they read, such as this one. It prints a `start` line before each step and its wall time
after, stops at the first failure with that step's output and a `rerun:` command, and ends with the
slowest steps. `--quick` keeps fmt, clippy and tests; `--plan` lists the steps without running them.
<!-- strip:web begin -->
It adds the ts-rs drift check when a DTO crate changed, and `make web-test` for `web/`.
<!-- strip:web end -->
<!-- strip:desktop begin -->
A change in `desktop/` runs that workspace's format check, clippy and tests.
<!-- strip:desktop end -->
`scripts/lint.sh` (workflows, shell, spelling) runs only with `--all`. Coverage, the Postgres/Valkey
integration tests, per-feature builds, cross-target clippy, the semver check, the formal
checks (`scripts/verify.sh`) and the jobs of the other workflows are left to CI.
`scripts/check.sh` is the simpler gate: fmt, clippy, deny and tests whatever changed, in low-disk
mode on a small VM.

What makes it fast, and why:

- **Desktop is its own workspace.** Rune is a 259 MB git dependency once fetched
  ([S1](docs/benchmarks.md#sizes)), with a GPU stack. Excluding `desktop/` means root
  `cargo check`/`test` never fetch it, resolve it, or feature-unify the shared crates against it.
- **One feature set per dependency.** Every crate inherits deps from `[workspace.dependencies]`,
  so `cargo test -p reseetz-core` followed by a full build doesn't rebuild shared deps with different
  features. ([not yet measured](docs/benchmarks.md#not-yet-measured))
- **`ring` everywhere, no aws-lc.** rustls, tokio-rustls and rcgen run on `ring` (default
  features off), so there's no `aws-lc-sys` CMake build in the graph. The HTTP client's connector
  does TCP + rustls itself instead of pulling in reqwest + hyper-rustls + a platform verifier.
  ([not yet measured](docs/benchmarks.md#not-yet-measured))
- **One version per crate.** `deny.toml` bans duplicate crate versions (each duplicate compiles a
  crate and its subtree twice), aws-lc and OpenSSL; the CI `static` job enforces it. Versions of
  crates a framework also uses track the framework: `tokio-tungstenite` stays on the version axum
  uses and moves when axum does. ([not yet measured](docs/benchmarks.md#not-yet-measured))
- **Minimal features.** axum, hyper, hyper-util, tokio, tower-http, clap: default features off,
  only what's used switched on. ([not yet measured](docs/benchmarks.md#not-yet-measured))
- **Profiles.** `dev`: `line-tables-only` debuginfo for our crates, none for deps (smaller
  objects, faster links). `ring`/`rustls` are optimized even in dev so TLS tests stay fast.
  `release` keeps incremental + 16 codegen units for quick optimized builds; `dist` (thin LTO,
  1 CGU) is only for shipping. `ci` drops debuginfo and incremental entirely.
  ([not yet measured](docs/benchmarks.md#not-yet-measured))
- **Linkers.** macOS uses ld-prime and Linux x86_64 uses rust-lld by default, so nothing is set;
  Windows MSVC is pointed at rust-lld in `.cargo/config.toml`.
  ([not yet measured](docs/benchmarks.md#not-yet-measured))
- **Tests.** Doctests are off (each compiles and links its own binary); integration tests live in
  a single `tests/e2e.rs` binary; nextest runs test binaries in parallel. Time is injected via
  `Clock`, retries via `Sleeper`, so unit tests never sleep. All tests after a one-line edit:
  [B3](docs/benchmarks.md#build-loop).
- **sccache (optional).** With `make tools`, `export RUSTC_WRAPPER=sccache` shares compiled deps
  across git worktrees and clones. ([not yet measured](docs/benchmarks.md#not-yet-measured))
- **Many worktrees.** Each worktree has its own `target/`: 1.19 GB once tests are built
  ([S3](docs/benchmarks.md#sizes)). `make worktree NAME=<branch>` and the recommended setup for
  running several on one machine are in [docs/development.md](docs/development.md#working-in-several-worktrees).

CI (`.github/workflows/ci.yml`): `static` (formatting, dependency policy, scripts, written rules: no compile) · `lint` (clippy, check-mode cache)
· `cross` (clippy for the macOS and Windows targets from Linux via `scripts/cross-clippy.sh`, loom tests)
· `test` (nextest, JUnit) · `coverage` (`cargo llvm-cov nextest`, fails below the line-coverage
floor `COVERAGE_FLOOR` in the `Makefile`, which only ever rises; `lcov.info` artifact) ·
`integration` (one build, tested on Postgres 15–18 and Valkey 8, TLS to Postgres) · `build` (release `reseetz` artifact),
each with its own
cache entry saved only from `main` ([ci-setup](https://github.com/tinkworks/ci-setup) in the jobs a PR runs,
[rust-cache](https://github.com/Swatinem/rust-cache) in the others), `--locked`,
`CARGO_INCREMENTAL=0`, debuginfo-free `ci` profile, prebuilt tools via `taiki-e/install-action`.
`features`, `integration`, `coverage` and `build` don't run on PRs. A PR's superseded runs are
cancelled and docs- or web-only PRs skip the Rust steps; main's runs are
coalesced (never cancelled; one run covers every merge since the last), and any job can be re-run
alone at any commit to bisect a red main ([docs/ci.md](docs/ci.md)). The desktop workflow builds nightly on macOS, Linux and Windows, and only
when something it depends on changed since the last successful nightly (or on demand). CI wall
time and per-job times: [B4, B5](docs/benchmarks.md#build-loop).

## Mapping from golang-build

| golang-build | reseetz |
| --- | --- |
| `cmd/server` (gorilla/mux) | `reseetz serve` / `reseetz-server` (axum + hyper-util) |
| `internal/handlers`, `internal/middleware`, `internal/httpmw` | `reseetz-server` routes + tower layers (request id, trace, catch-panic, timeout, gzip, secure headers, traffic) |
| `internal/httpserver`, `internal/shutdown` | `reseetz_server::serve` + `shutdown_signal` (graceful drain, readiness flip) |
| `internal/healthcheck` | `reseetz_server::Probe`, parallel with per-probe timeout |
| `cmd/loadgen` | `reseetz loadgen` / `reseetz_client::loadgen`, and the desktop app's load card |
| `cmd/onboard --preset --yes` | `reseetz env --preset` |
| `cmd/admin` TUI | `reseetz admin`, and the desktop app (traffic, health, embedded server) |
| `internal/clock`, `idgen`, `random`, `retry`, `circuitbreaker`, `ratelimit`, `kv`, `eventbus`, `paginator`, `tokens` | `reseetz-core` modules, `reseetz-tokens` |
| River jobs | `reseetz-jobs`, `reseetz jobs`, `reseetz serve --jobs` |
| — | `reseetz-tls`, `reseetz-tunnel`, HTTP/2, `wss://`, mTLS |

Not ported (yet): the web SPA.

## Releases

A release is a reviewed PR. Each user-visible change lands with its own fragment in
[`changelog.d/`](changelog.d/README.md) (the `Changelog` check asks for one); then:

```bash
make release VERSION=0.2.0        # scripts/release/release.sh: opens the "Release v0.2.0" PR
```

`release.sh` refuses a dirty tree, an existing tag or nothing to release. It branches
`release/v0.2.0` from `origin/main`, sets both versions and the internal pins, refreshes the
lockfiles without upgrading anything, folds the fragments and any `[Unreleased]` entries into
`## [0.2.0] - date` of [CHANGELOG.md](CHANGELOG.md) (deleting the fragments), and opens the PR with
that section as its body. Merging it runs `.github/workflows/release.yml`.
The design is in `docs/research/release-pipeline.md`.

- **What runs:** in the `verify` job, [release-plan](https://github.com/tinkworks/release-plan) picks a
  mode (`scripts/release/plan.sh`, version pinned in `ci/tools.txt`). A push to `main` that raised `workspace.package.version` to a version with no tag is a **release**; any other
  push to `main` is a **skip** (nothing else runs). "Run workflow", the release PR, any other PR
  that raises the version and PRs touching the release machinery are a **dry run**; other PRs that
  touch `Cargo.toml` skip. A version that went down to one with no tag, versions that
  don't agree, or a fact it can't read, fails the job. A pushed `vX.Y.Z` tag is still a release, for the manual path
  (`scripts/release/bump.sh 0.2.0 --push` commits and tags locally); it must match the version.
- **The tag comes last:** the release is a draft until everything is uploaded, attested and
  verified; publishing it creates `v0.2.0` at the merged commit. A failed release leaves no tag.
- **Safe to rerun:** if a run dies partway, "Re-run failed jobs" finishes it. An existing draft
  gets `gh release upload --clobber`, a published release is left alone, the image index is
  re-tagged, the tap commit is skipped when the formula is unchanged, and crates already on
  crates.io are skipped.
- **Gates:** `desktop/Cargo.toml` must match `workspace.package.version`, the commit must be on
  `main`, and the CI workflow must have passed on that SHA (it waits up to 20 minutes). A `-`
  suffix (`0.2.0-rc.1`) makes a prerelease: no `latest`, no Homebrew.
- **CLI:** `reseetz` is built for 7 targets on native runners, with no caches and with
  `--locked --profile dist --features full` (web UI included):
  - Linux gnu and musl, x86_64 and aarch64
  - macOS aarch64 and x86_64
  - Windows MSVC (static CRT)

  Each target ships an archive `reseetz-<ver>-<target>.tar.gz|zip` and a CycloneDX SBOM.
- **Desktop app:** a macOS `.app` (ad-hoc signed), a Linux tar.gz and a Windows zip.
- **Checks before publishing:** one sorted `SHA256SUMS`. Each archive is unpacked and
  smoke-tested from there on a clean runner of its own OS/arch (musl inside Alpine). The image is smoke-tested per arch.
- **Publishing:** a draft release is uploaded, gets an `actions/attest` provenance attestation
  over `SHA256SUMS`, is verified with `gh attestation verify`, and is then published. After that:
  SBOM attestations, the multi-arch `ghcr.io/tinkworks/reseetz` image (BuildKit provenance + SBOM
  and an attestation), and `Formula/reseetz.rb` in `tinkworks/homebrew-tap`.
- **Dry runs:** "Run workflow" (`workflow_dispatch`), the release PR (`release/` branch), and any
  PR touching `release.yml`, `scripts/release/` or `ci/Dockerfile`, run everything up to
  publishing. Nothing is pushed, and the artifacts are kept for 14 days. Merge the release PR once
  its dry run passes: a target that fails to build, or a macOS binary that won't load on macOS 15,
  then fails before the tag instead of after.

**One-time setup before the first release:**

1. `scripts/release/setup-github.sh` creates the `release` and `crates-io` environments, each
   deployable only from branch `main` and tags `v*` (or Settings → Environments by hand).
   Optionally add yourself as a required reviewer on `release` for a last check before anything
   goes public.
2. In that environment, add the secret **`HOMEBREW_TAP_TOKEN`**: a fine-grained personal access
   token for `tinkworks/homebrew-tap` with **Contents: Read and write**. It is the only secret.
   GHCR, the release and the attestations use the workflow's `GITHUB_TOKEN`. Without the secret,
   only the `homebrew` job fails; the release itself still publishes.
3. Optional repository variables: `RELEASE_DESKTOP=false` skips the desktop app,
   `HOMEBREW_TAP=false` skips the tap.
4. After the first publish, make the GHCR package public (Package settings → Change visibility).
   Then update the tap's `formula-audit.yml`, which only audits `auto-mobile` today.

### crates.io (opt-in)

Every crate inherits `publish = false`, so nothing goes to crates.io until a crate opts in by
deleting its `publish.workspace = true` line. From then on each release run:

- **Packages** every publishable crate with `cargo package --locked` (dry runs too): each is built
  from its `.crate`, the way users get it. A packaging failure stops the release.
- **Publishes** after the GitHub release, with no stored token: the `crates-io` job swaps its OIDC
  token for a 30-minute crates.io token (trusted publishing) and revokes it when done.
  `scripts/release/publish.sh` checks each `name version` against the sparse index and runs one
  `cargo publish --locked -p a -p b ...` for the rest, in dependency order. A rerun after a rate
  limit or network error carries on where it stopped; a rerun of a finished release publishes
  nothing and succeeds.
- **Checks semver** with `cargo semver-checks` against each crate's last published version, so a
  breaking change in a minor or patch bump fails before anything is published. A crate's first
  release has no baseline and skips it.
- **Checks every PR** the same way (CI `semver` job, `publish.sh api`) once a crate has a release:
  while its version is still the published one, the PR is checked as a minor release, so any
  breaking change to its public API fails. For an intended break, label the PR `breaking-change`
  and re-run the job.

Internal dependencies are pinned exactly in root `[workspace.dependencies]`
(`reseetz-core = { path = "crates/reseetz-core", version = "=0.1.0" }`); `make release` rewrites the pins
with the version. Every crate already has a `README.md`, links to the license files and docs.rs settings.
What a crate needs before it can opt in:

- Every internal crate it depends on is publishable too (crates.io needs them all).
- No git dependencies (crates.io rejects them).
- Nothing embedded from outside the crate directory (`reseetz-db` keeps its migrations in
  `crates/reseetz-db/migrations` for this; an e2e test fails on an `include_str!` that climbs out).
  Tests that read outside it go in `exclude`, as `apps/reseetz` does with `tests/`. `reseetz-web` embeds
  `web/dist` in a checkout; for the packaged crate the release copies the built UI into the
  crate's gitignored `dist/`, which its `include` packages, so a published `reseetz-web` serves the UI.
  cargo counts that copy as uncommitted, so `publish.sh` passes `--allow-dirty` only after
  checking that git shows no modified or untracked file.

**First release, in this order** (before the first release that publishes a crate). Trusted
publishing can't create a crate, so a crate crates.io has never seen would fail the release's last
job; the `verify` job checks for that first (`scripts/release/preflight.sh`): an error on a
release, a warning on the release PR's dry run.

1. Environments: `scripts/release/setup-github.sh` (creates `crates-io` with its rules).
2. First publish with a token: a crates.io API token with the `publish-new` scope, given with
   `cargo login < token-file` (pasted into `cargo login`, it stays in the scrollback) or
   `CARGO_REGISTRY_TOKEN`. Then `scripts/release/first-publish.sh` publishes the crates crates.io
   has never seen. crates.io allows 5 new crates at once, then about one every 10 minutes: for
   more than 5, rerun it at the time the 429 names (published crates are skipped).
3. Trusted publishers: `first-publish.sh` ends by printing each crate's page and the values
   (this repository, workflow `release.yml`, environment `crates-io`).
4. Revoke the token.
5. Merge the release PR, only now: merging earlier races the bootstrap.

## Repository security

- Only collaborators can open issues and pull requests (interaction limit; GitHub caps it at six
  months, so it needs renewing — currently until 2027-05-21).
- `main` can't be deleted, force-pushed, or given merge commits. Pull requests need the
  `ci` check green and squash-merge; repository admins may push directly. Tags are
  immutable.
- Actions: only GitHub-owned actions plus `Swatinem/rust-cache`, `taiki-e/install-action` and `tinkworks/ci-setup`,
  all pinned to commit SHAs (Dependabot updates the pins); the workflow token is read-only;
  checkout doesn't persist credentials; outside contributors' workflow runs need approval.
- Secret scanning with push protection, Dependabot alerts and security updates, private
  vulnerability reporting ([SECURITY.md](SECURITY.md)).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option, the Rust ecosystem's usual dual license. Unless you explicitly state otherwise, any
contribution intentionally submitted for inclusion in this project by you, as defined in the
Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
