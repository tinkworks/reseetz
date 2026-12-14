# Fast paths for the inner loop. Everything is plain cargo underneath.
.PHONY: check test stress coverage props lint lint-scripts fmt deny unsafe ci hooks watch worktree run serve serve-tls dist docker docker-dev tools release

check:            ## type-check everything (no codegen, no link): the inner loop
	cargo check --all-targets

test:             ## run tests with nextest (falls back to cargo test)
	@command -v cargo-nextest >/dev/null && cargo nextest run || cargo test

stress:           ## tests on an overloaded host on purpose: libtest + nextest under a CPU/fork burner (ARGS="-p crate")
	scripts/stress.sh $(ARGS)

# Line-coverage floor: a ratchet. Raise it when coverage rises, never lower it. `make coverage`
# needs cargo-llvm-cov (`make tools`) and `rustup component add llvm-tools-preview`.
COVERAGE_FLOOR := 79

coverage:         ## line coverage under nextest; fails below COVERAGE_FLOOR, writes lcov.info
	cargo llvm-cov nextest --locked --workspace --cargo-profile ci --profile ci \
		--lcov --output-path lcov.info --fail-under-lines $(COVERAGE_FLOOR)
	cargo llvm-cov report --profile ci --summary-only

.PHONY: gates
gates:            ## fmt check, clippy, deny, tests; low-disk mode on a small VM (scripts/check.sh)
	scripts/check.sh

lint:
	cargo clippy --all-targets -- -D warnings

fmt:
	cargo fmt --all

deny:             ## dependency policy: duplicates, banned crates, advisories, licenses
	cargo deny check

unsafe:           ## unsafe only in the boundary crates repo-rules.toml lists
	scripts/check-unsafe.sh

ci:               ## CI's commands, fastest first (coverage, integration, cross-target clippy stay in CI); `scripts/prepush.sh` alone runs only what your change affects
	scripts/prepush.sh --all

hooks:            ## pre-push runs scripts/prepush.sh (skip once: git push --no-verify)
	scripts/install-hooks.sh

watch:            ## re-check on save (bacon); `bacon test`, `bacon clippy` for other jobs
	bacon

worktree:         ## new worktree NAME beside this checkout (REUSE=old reuses a finished one's target/)
	@test -n "$(NAME)" || { echo "usage: make worktree NAME=branch [REUSE=finished-worktree]" >&2; exit 2; }
	scripts/worktree.sh $(if $(REUSE),--reuse $(REUSE)) $(NAME)

serve:
	cargo run -p reseetz -- serve

serve-tls:
	cargo run -p reseetz -- serve --addr 127.0.0.1:8443 --self-signed

# strip:web begin
.PHONY: web web-dev web-test serve-web web-e2e types
web:              ## build the web UI into web/dist (embedded by `--features web`)
	cd web && bun install --frozen-lockfile && bun run build

web-dev:          ## Vite dev server on :5173, proxying /api, /healthz, /readyz, /ws to `make serve`
	cd web && bun run dev

web-test:         ## web lint, types, unit tests with coverage gate, dead code
	cd web && bun run validate

serve-web: web    ## reseetz serve with the embedded UI on http://127.0.0.1:8080
	cargo run -p reseetz --features web -- serve

web-e2e: web      ## Playwright + axe against `reseetz serve --features web`
	cargo build --profile ci -p reseetz --features web
	cd web && RESEETZ_BIN=../target/ci/reseetz bun run e2e

TYPES_GEN = TS_RS_LARGE_INT=number cargo test -q -p reseetz-server -p reseetz-core -p reseetz-tokens --features ts export_bindings
types:            ## regenerate web/src/api/gen from the Rust DTOs (ts-rs); CI fails on drift
	rm -rf web/src/api/gen
	TS_RS_EXPORT_DIR=$(CURDIR)/web/src/api/gen $(TYPES_GEN)

types-check:      ## fail if web/src/api/gen is stale (generates into target/types-check, leaves the tree alone)
	rm -rf target/types-check
	TS_RS_EXPORT_DIR=$(CURDIR)/target/types-check $(TYPES_GEN)
	diff -r target/types-check web/src/api/gen

# strip:web end
release:          ## open the release PR for VERSION; merging it publishes (manual tag: scripts/release/bump.sh)
	@test -n "$(VERSION)" || { echo "usage: make release VERSION=x.y.z" >&2; exit 2; }
	scripts/release/release.sh $(VERSION)

# strip:desktop begin
.PHONY: desktop desktop-test desktop-snap
desktop:
	cd desktop && cargo run

desktop-test:
	cd desktop && cargo test

desktop-snap:     ## render the desktop app headless to panel.png
	cd desktop && cargo run -- --snap ../panel.png --scene demo

# strip:desktop end
dist:             ## smallest, fastest binary (thin LTO, 1 CGU)
	cargo build --profile dist -p reseetz

docker:           ## shipping image (thin LTO)
	docker build -f ci/Dockerfile -t reseetz:latest .

docker-dev:       ## quick local image (release profile, incremental)
	docker build -f ci/Dockerfile --build-arg PROFILE=release -t reseetz:dev .

tools:            ## dev tools as prebuilt binaries, at CI's versions (ci/tools.txt)
	@command -v cargo-binstall >/dev/null || cargo install --locked $$(scripts/ci/tools.sh binstall cargo-binstall)
	cargo binstall -y --locked $$(scripts/ci/tools.sh binstall cargo-nextest bacon sccache cargo-deny cargo-llvm-cov typos zizmor)
	scripts/ci/actionlint.sh
	@echo "shellcheck $$(scripts/ci/tools.sh version shellcheck): install it from its release or your package manager"

props:            ## property and model tests (tear) at 20x the runs, random seed (docs/development.md)
	PBT_MAX_RUNS=$${PBT_MAX_RUNS:-50000} cargo test --workspace --lib -- props model
	PBT_MAX_RUNS=$${PBT_SOCKET_RUNS:-1000} cargo test --workspace --lib -- sockets

lint-scripts:     ## workflows, shell scripts, spelling, workflow security (scripts/lint.sh)
	scripts/lint.sh
