# Using this repository as a template

A new project starts as a copy of this tree that still builds and passes its tests, then gets
renamed in one command. The template has no `{{placeholders}}`: it stays a working project.
Its own checks (the `Template` workflow, the `new-tool` skill) are deleted in step 4, and so is
the `Strip` workflow, which fails in any project that keeps and documents a component it strips.

## 1. Create the repository

"Use this template" on GitHub, or:

```bash
gh repo create you/acme-tools --private --template tinkworks/rust-build --clone
```

## 2. Rename

```bash
scripts/template/init.py --name acme --bin acme --repo you/acme-tools --license dual --dry-run
scripts/template/init.py --name acme --bin acme --repo you/acme-tools --license dual
```

- `--name` is the crate prefix: `rb-core` → `acme-core`, `rb_core::` → `acme_core::`, `RB_*`
  environment variables → `ACME_*`, the `rb_` metric names → `acme_`.
- `--bin` is the CLI and its package (`rb serve` → `acme serve`, `apps/rb` → `apps/acme`); it
  defaults to `--name`.
- `--repo` replaces `tinkworks/rust-build` everywhere: the GHCR image, the Homebrew tap and formula
  (`you/homebrew-tap`), `CODEOWNERS`, `SECURITY.md`'s advisory link, the README title, the desktop
  bundle id (`com.you.`).
- `--license` is the project's license, decided now: changing it after outside contributions needs
  every contributor's consent. `dual` (`MIT OR Apache-2.0`, the template's) is the Rust
  ecosystem's usual choice and what a project publishing crates usually wants: Apache-2.0 adds a
  patent grant, MIT keeps GPLv2 compatibility. `fsl` (FSL-1.1-ALv2, this repository's own), `mit` or `apache` sets that one license in every
  manifest, removes the other `LICENSE-*` file and each crate's link to it, and rewrites the
  README's License section and CONTRIBUTING's line. The release reads it from
  `Cargo.toml` for the image labels (`scripts/release/license.sh`) and the Homebrew formula
  (`release-plan brew`); an e2e test fails if the files or the labels' license disagree. Left out,
  the license stays as it is.

It refuses a dirty tree, so `git diff` shows exactly what it did, and it records where the project
came from in `.template.toml` (step 7). It rewrites every tracked text
file, moves the renamed paths, re-locks the workspace members in each `Cargo.lock` (nothing else
is updated), runs rustfmt, and lists anything that still names the template (`--strict` makes that
an error). A second run changes nothing. Links to other repositories it can't know about
(`kaeawc/golang-build`, the waaagh action) stay and aren't listed.

Then check and commit:

```bash
cargo c && cargo lint && cargo t
git add -A && git commit -m "Rename from the template"
```

## 3. Delete what you won't use

`scripts/template/strip.py --drop <components>` removes the optional parts (the desktop app,
the web UI, the TLS tunnel, fuzzing, the `unsafe` boundary example) and everything that refers
to them; `--list` names them and [docs/strip.md](strip.md) says what each removes. Run it on a
clean tree, then `cargo c && cargo t` and commit. The server's database and job parts can't be
stripped yet: delete `crates/rb-jobs` or `crates/rb-db` by hand if you must, and `cargo c` names
what still refers to them.

`app-broker.yml`, `ci-tick.yml` and `travel-sweep.yml` only work with the waaagh GitHub App (secrets `GH_APP_ID`,
`GH_APP_PRIVATE_KEY`); delete all three unless you install it.

## 4. Delete the template's own files

- `scripts/template/check.sh` and `.github/workflows/template.yml`: they check the template
  itself and fail in a renamed tree. Keep `scripts/template/init.py` and `update.sh`,
  `.template.toml` and this file: they bring in later template changes (step 7).
- `.claude/skills/new-tool/` and `scripts/template/new-tool-check.sh`: they make new tools from the
  template itself.
- `.claude/skills/dogfood/`: the template's own improvement loop.
- `CHANGELOG.md`: keep the header, empty `## [Unreleased]`; delete the fragments in
  `changelog.d/` (keep its `README.md`).
- `docs/research/`: the template's design notes. Delete it, or keep what you want to cite.
- `docs/benchmarks.md`: every row is a measurement of the template on its machines. Delete the
  rows (keep the format notes), then measure your own; the README quotes rows by id, so update
  or drop those sentences with them (`cargo t` checks that the README's row links resolve).
- The README: replace the introduction and "Mapping from golang-build".

## 5. Repository settings

The README's "Repository security" section lists what the template's own repository has on. On
the new one:

- **Branch rules** for `main`: require the `ci` check, squash merges only, no deletion or force
  push. Tag rules: tags immutable.
- **Actions:** allow GitHub-owned actions plus `Swatinem/rust-cache`,
  `taiki-e/install-action` and `tinkworks/ci-setup` (the workflows pin them by SHA); workflow token read-only; require
  approval for outside contributors' runs.
- **Security:** secret scanning with push protection, Dependabot alerts and security updates,
  private vulnerability reporting.
- **Interaction limit** (collaborators only): `interaction-limits.yml` renews it monthly with an
  `INTERACTION_LIMITS_TOKEN` secret (a fine-grained token with Administration: write). Without the
  secret its scheduled run fails; delete the workflow if you don't want the limit.
- **Labels:** `scripts/repo/labels.sh` creates the triage labels ([docs/triage.md](triage.md)) and
  the two the workflows read, `no-changelog` and `breaking-change`.

## 6. Releases

The README's "Releases" section, in order: `scripts/release/setup-github.sh` for the `release`
and `crates-io` environments, the `HOMEBREW_TAP_TOKEN` secret (or the `HOMEBREW_TAP=false`
variable), and the first crates.io publish if a crate opts in. For the tap, `FORMULA_DESC` in
`release.yml` is the formula's description, and the tap's README needs a row with the same one.
Then `make release VERSION=X.Y.Z`.

## 7. Updating from the template

A copy from a template keeps no link to the template's history, so fixes to the shared plumbing
(build profiles, lints, CI, scripts, the test kit) would otherwise never reach the project.
`.template.toml` records the template, your names, and the template's tree at the copy:

```bash
scripts/template/update.sh                          # template commits you haven't taken, one line each
scripts/template/update.sh --patch | git apply --reject   # their diff, with your names
scripts/template/update.sh --mark                   # after committing: record them as taken
```

The first run adds a `template` remote, finds the template commit whose tree matches the copy and
records it in `.template.toml`; commit that. The list covers only the paths a derived project
shares with the template (`paths` in `update.sh`): build and lint config, `repo-rules.toml`, `.github`, `ci/`,
`scripts/`, `rb-testkit` and the development docs. Each template commit there says in its subject
what changed, so the list reads as the changes to consider. `--patch` renames the diff with the
same rules as `init.py` (the template's own files in `scripts/template/` keep its names, as
`init.py` left them); `git apply --reject` applies what fits and leaves a `.rej` file for each
hunk where your copy has moved on (a 3-way `-3` can't work: the patch's blob ids are the
template's, its text is renamed). Take what
fits, skip the rest, and `--mark` either way so the next list starts after it.

## Transferring the repository

A transfer or rename (to an organization, say) leaves every hard-coded `owner/name` pointing at the
old one. GitHub redirects most web links, but not all git clients follow the redirect, and
identity checks compare the name exactly, so they turn off without failing. Replace the old
`owner/name` everywhere (`git grep -n old-owner/old-name`), which covers:

- `.github/home-repository`: the self-hosted runner gate ([ci.md](ci.md#self-hosted-runners)).
  Until it's updated, Hosts runs on hosted runners and warns on every run.
- `Cargo.toml`'s `repository` (and `homepage`, if set): crates.io and docs.rs link to it.
- The README's badges, clone URLs and install commands; `SECURITY.md`'s advisory link; `CODEOWNERS`.
- `release.yml`'s `IMAGE` (`ghcr.io/owner/name`) and the Homebrew tap (`owner/homebrew-tap`):
  existing users' `brew` and `docker pull` keep the old names until they switch.
- `.template.toml`'s `repo`.

Outside the tree: crates.io trusted publishers name the repository, so re-add them under the new
name (`scripts/release/first-publish.sh` prints the values); redo the environments and secrets if
the repository was recreated rather than moved (step 5, step 6).

