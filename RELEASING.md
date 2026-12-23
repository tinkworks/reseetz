# Releasing reseetz

Merging the release PR publishes a release, or pushing a `vX.Y.Z[-pre]` tag does. The workflow is
[.github/workflows/release.yml](.github/workflows/release.yml).

## One-time setup

1. Create the workflow environments (needs `gh` with admin on the repository):

   ```bash
   scripts/release/setup-github.sh
   ```

   It creates `release` and `crates-io`, each deployable only from branch `main` and tags `v*`.
   Safe to rerun. See [scripts/release/setup-github.sh](scripts/release/setup-github.sh).

2. Add the `HOMEBREW_TAP_TOKEN` secret in the `release` environment: a fine-grained PAT with
   Contents: read/write on `tinkworks/homebrew-tap`. To skip the Homebrew tap, set the repository
   variable `HOMEBREW_TAP=false`. GHCR and attestations use `GITHUB_TOKEN`.

   `scripts/release/preflight.sh` runs in the `verify` job before anything builds: it warns on a dry
   run and errors on a release for missing setup (an unpublished publishable crate). It cannot check
   secrets.

3. Only if a crate publishes to crates.io: see [crates.io](#cratesio) below.

### crates.io

No crate publishes to crates.io today. Root `Cargo.toml` sets `[workspace.package] publish = false`,
and every crate inherits it with `publish.workspace = true`, so release-plan finds nothing
publishable and every command is a no-op. A crate opts in by dropping `publish.workspace = true`
from its `Cargo.toml`. release-plan is the pinned binary in `ci/tools.txt`
(`scripts/ci/pinned-binary.sh tinkworks/release-plan`).

Once a crate opts in, before the first release:

- Run `scripts/release/first-publish.sh`: trusted publishing cannot create a crate, so each crate's
  first version goes up once by hand. It needs a crates.io API token with the `publish-new` scope,
  in `CARGO_REGISTRY_TOKEN` or via `cargo login < token-file`; revoke the token afterwards.
- Add a trusted publisher for each crate (crates.io → the crate → Settings → Trusted Publishing):
  repository `tinkworks/reseetz`, workflow `release.yml`, environment `crates-io`. The
  `setup-github.sh` environments cover the GitHub side.

## Normal release

```bash
make release VERSION=X.Y.Z
```

This runs `scripts/release/release.sh X.Y.Z` (version `X.Y.Z` or `X.Y.Z-pre`). It requires a clean
working tree and refuses an existing tag (locally or on `origin`) or an existing branch on `origin`.
It then:

1. Branches `release/vX.Y.Z` from `origin/main`.
2. Runs `scripts/release/set-version.sh X.Y.Z`: rewrites `[workspace.package] version` and the exact
   `=X.Y.Z` pins on internal path dependencies in root `Cargo.toml`.
3. Refreshes both lockfiles without upgrading anything: `cargo update --workspace --offline`.
4. Runs `release-plan changelog cut X.Y.Z <date>`: folds `changelog.d/` fragments and any
   `## [Unreleased]` entries into `## [X.Y.Z] - <date>`, deletes the fragments and leaves Unreleased
   empty. `RELEASE_DATE` overrides today's UTC date.
5. Commits `Release vX.Y.Z`, pushes the branch, and opens a PR titled `Release vX.Y.Z` whose body
   is that changelog section plus a note to merge once the dry run passes.

The PR runs the Release workflow as a dry run: every target is built, packaged, checksummed,
checked against the `cargo binstall` metadata and smoke-tested, the image is built and smoke-tested,
the Homebrew formula is rendered, and publishable crates (if any) are packaged from their `.crate`.
Nothing is pushed, attested or published; artifacts are kept for 14 days. Dry runs also run for
`workflow_dispatch`, PRs from `release/*`, a PR that raises the version, and PRs that edit the release
machinery. Merge the release PR once its dry run passes: a broken target then fails before the tag.

Merging the release PR to `main` starts the Release workflow in release mode. Its `verify` job checks
setup (as an error), that the commit is on `main`, and waits up to 20 minutes for CI to pass on that
commit. Then:

- `build-cli` builds the `dist` profile of `reseetz` for seven targets
  (`x86_64`/`aarch64` Linux gnu and musl, `x86_64`/`aarch64` macOS, `x86_64` Windows MSVC), writes a
  CycloneDX SBOM per target, and `scripts/release/package-cli.sh` packages each as
  `reseetz-<version>-<target>.tar.gz` (`.zip` on Windows) with one top-level directory holding the
  binary, `README.md` and the `LICENSE-*` files.
- `checksums` writes one sorted `SHA256SUMS`, checks `apps/reseetz/Cargo.toml`'s `[package.metadata.binstall]`
  templates against the archives (`scripts/release/check-binstall.sh`), and renders the Homebrew
  formula (`release-plan brew`).
- `smoke-cli` verifies the checksum, unpacks an archive and runs `scripts/release/smoke-cli.sh`
  (`--version`, `verify` on a golden and a changed receipt, `key`, and `proxy`: an exchange, a clean
  stop and its receipt; on Windows, that `key new` refuses); the musl targets run under Alpine to
  prove they are static.
- `docker` builds the per-arch image natively from `ci/Dockerfile` and smoke-tests it (version,
  non-root user, and the proxy with `--network host`: a key, an answer, a clean stop).
- `crates` packages any publishable crates (a no-op today).
- `release` attests build provenance and verifies the attestation, creates a draft GitHub release for
  `vX.Y.Z` at the released commit (notes from `scripts/release/notes.sh`: changelog section, commits
  since the previous tag, install/verify commands) with `dist/*` attached, then publishes it. It
  publishes only a draft it made itself, and warns of one that is left over. Publishing creates the
  tag `vX.Y.Z` if it does not exist yet. Tags are only made for published releases, and an already-published release is left alone. Re-run failed jobs to finish a broken
  release: every publishing step is safe to rerun.
  A rerun that builds again gets archives with other checksums: once the release is published, its own files
  are used from there on, with a warning, for the SBOM attestations and the formula. If they don't match their
  `SHA256SUMS`, or can't be shown to come from this workflow and the released commit, the job fails.
- After `release`: `attest-sbom` attests each archive's SBOM; `ghcr` pushes the multi-arch index to
  `ghcr.io/tinkworks/reseetz` tagged with the version (plus `major.minor` and `latest` for stable
  versions; both move only forward), attests it and verifies it; `formula` renders the Homebrew formula and runs the
  tap's check on it, without the token, and `homebrew` then pushes it to `tinkworks/homebrew-tap`, for stable
  versions unless `HOMEBREW_TAP=false` and never over a newer version's; `crates-io` runs when a crate is publishable, uses crates.io
  trusted publishing (OIDC token, no stored registry secret), checks for accidental breaking changes
  with `cargo semver-checks`, and publishes pending crates with `release-plan publish`.

## Manual path

`scripts/release/bump.sh` commits and tags locally instead of opening a PR:

```bash
scripts/release/bump.sh X.Y.Z --push
```

It requires a clean tree on `main`, level with `origin/main`, and no existing tag `vX.Y.Z`. It runs
`scripts/release/set-version.sh X.Y.Z`, refreshes the lockfiles with `cargo metadata --format-version
1`, folds a present `CHANGELOG.md` `## [Unreleased]` heading into the new version (it does not fold
`changelog.d/` fragments), runs `cargo c && cargo lint && cargo t`, commits `Release vX.Y.Z`, and
creates annotated tag `vX.Y.Z`. With `--push` it pushes both atomically (`git push --atomic origin
main vX.Y.Z`); without it, it prints that command. Pushing the tag starts the Release workflow,
which waits for CI on that commit.

## Changelog fragments

User-visible changes add a fragment described in [changelog.d/README.md](changelog.d/README.md):
`changelog.d/<slug>.<kind>.md` with `kind` one of `added`, `changed`, `deprecated`, `removed`,
`fixed`, `security`. `release-plan changelog check` checks names and bodies (`cut` folds
fragments at release, `section` prints a version's entries).

## What not to do

- Do not hand-edit `CHANGELOG.md` for a change: add a fragment instead.
- Do not move or reuse a tag: tags are immutable, and `release.sh` and `bump.sh` refuse an existing
  one.
