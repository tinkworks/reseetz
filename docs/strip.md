# Strip

The template carries more than most projects need: a desktop app, a web UI, a TLS tunnel, fuzz
targets and an example of an `unsafe` boundary crate. `scripts/template/strip.py` removes the
ones a project doesn't want, so a CLI-only, server-only or desktop-free project starts clean
instead of deleting directories and then chasing what still refers to them.

```bash
scripts/template/strip.py --list                                  # the components
scripts/template/strip.py --drop desktop,web --dry-run            # what would change
scripts/template/strip.py --drop desktop,web                      # remove them
scripts/template/strip.py --drop desktop,web --check              # nothing of them is left
```

Run it on a fresh copy (or a clean branch), then commit the result: `git diff` shows what it did.
It needs `python3` and, when Rust files change, `cargo` (it re-locks with `cargo update
--workspace`, which only drops packages nothing uses any more, and runs `cargo fmt --all`;
`--no-cargo` skips both). Running it again with the same components changes nothing, and a
later run can drop more.

## Components

| Component | Removes |
| --- | --- |
| `bazel` | `MODULE.bazel`, `bazel/`, every `BUILD.bazel`, `.bazel*`, `.github/workflows/bazel.yml` and `docs/bazel.md`. Cargo builds everything on its own. |
| `desktop` | `desktop/` (the Rune app, its own workspace and lockfile), `desktop.yml`, the release jobs `build-desktop` and `smoke-desktop` with `package-desktop.sh` and `smoke-desktop.sh`, the desktop parts of `plan.sh`, `set-version.sh`, `bump.sh`, `release.sh`, `notes.sh` and their e2e tests, the audit and Dependabot entries, the `desktop*` Makefile targets and bacon job, and the README, AGENTS.md and docs sections. |
| `web` | `web/`, `crates/reseetz-web`, the `web` feature of `apps/reseetz` (and its place in `full`), the ts-rs `ts` features and their `cfg_attr` lines, `web.yml`, the release `web` job and `web-dist` downloads, the Docker `web` stage, the audit and Dependabot entries, the `web*`/`types`/`serve-web` Makefile targets, the CLI smoke test's UI check, and the README "Web UI" section. |
| `tunnel` | `crates/reseetz-tunnel`, `reseetz tunnel` (`apps/reseetz/src/cmd/tunnel.rs` and its registration), the tunnel e2e tests, the `reseetz_tunnel_*` metrics families in `reseetz-telemetry`, the README "Tunnel" section and command row, and the `tunnel_path` and `allow_rules` fuzz targets (from `fuzz/Cargo.toml`, `fuzz.yml` and `docs/fuzzing.md`) when `fuzz` stays. |
| `fuzz` | `fuzz/` (its own workspace on nightly), `fuzz.yml`, `docs/fuzzing.md` and `cargo-fuzz` in `ci/tools.txt`. |
| `boundary-example` | `crates/reseetz-boundary-example` and `miri.yml`. The `allow` list of the rule `unsafe` in `repo-rules.toml` is then empty, so `unsafe` is allowed nowhere; `docs/unsafe-boundaries.md` says how to add the first crate. |

Each component also leaves the workspace (`members`, `exclude`, `[workspace.dependencies]`),
`Cargo.lock`, CI change detection (`ci/paths.txt`, `ci-verdict.toml`, `scripts/ci/fragment.sh`, `dispatch.sh`) and
`docs/ci.md` along with the rest.

### Dependencies between components

A component can declare that it needs another (`needs` in the table); dropping a component that
a kept one needs is refused, with the pair named. None of today's components needs another:

- `tunnel` and `fuzz`: two fuzz targets exercise the tunnel's parsers. They belong to `tunnel`,
  so dropping `tunnel` drops them and keeps the other targets; dropping `fuzz` alone keeps the
  tunnel. Either order, or both at once, works.
- `web` and `desktop` both talk to `reseetz serve`, which stays: neither needs the other.

`db`, `jobs` and `server` aren't components yet. They're wired into `reseetz-server` itself (the
store, the job client and `/metrics`), so taking one out means changing code, not deleting
it. They are the next candidates, and they will need `needs` (`jobs` needs `db`).

## What it doesn't touch

- **History.** `CHANGELOG.md`, the fragments in `changelog.d/` and `tools/` describe the
  project as it was; they may still name a dropped component.
- **Measurements.** Rows in `docs/benchmarks.md` and bullets in `docs/benchmarks-pending.md` are
  dated records of the tree as it was. Re-measure the ones you publish.
- **Names.** The crates, binary, image and Homebrew formula keep their `reseetz`/`reseetz` names.

## How a component is declared

Everything a component owns is in its entry in `COMPONENTS` (`scripts/template/strip.py`), or
marked where it lives:

- **Paths** deleted whole: its directories and the files only it uses.
- **Markers** in shared files, in the file's own comment syntax, so the full template behaves as
  if they weren't there. A line holding `strip:<component>` is removed; a block from a line
  holding `strip:<component> begin` to one holding `strip:<component> end` is removed with both
  marker lines. Blocks nest. In Rust `// strip:tunnel`, in TOML, YAML, shell, Makefiles and
  Dockerfiles `# strip:web` (on a line of its own where the format has no trailing comments:
  Dockerfiles, `.gitignore`, `ci/tools.txt`), in Markdown `<!-- strip:desktop begin -->`, and
  inside a Markdown table row's last cell.
- **Edits**: exact text replaced in one file, for prose and code blocks where a marker would
  show (an intro sentence, a README command). Each must apply to the template however the
  components before it were stripped; `strip-check.sh` strips them one at a time in both orders
  to prove it. An edit with `after=` is an alternative wording, there only once the components it
  names are gone; every other edit must match on its own (`strip_test.py` checks both).
- **Leftovers**: patterns that mean a file still refers to the component. `--check` fails on any
  match outside the history above.

A new line that belongs to a component (a workflow step, a README row, a Makefile target) gets a
marker, or an edit in the table, in the same PR. A marker naming an unknown component, or a block
that doesn't close, fails `strip.py` before it changes anything (and its unit tests, run by
`scripts/lint.sh`).

## CI

The template ran `scripts/template/strip-check.sh` in a `Strip` workflow on every PR and on main.
This repository doesn't: it keeps the `bazel` and `fuzz` components and documents them, so a
check that strips every component and fails on any mention of one always fails here. Run
`strip-check.sh` by hand if you change `strip.py`. It strips throwaway copies of the commit (the
presets below, then every component one at a time in both orders), strips each again to show
nothing changes, runs `--check` and lints the workflows and scripts that are left: seconds, no
build. With a full run, each preset also runs `cargo check`, `cargo nextest run`,
`cargo deny check`, `cargo clippy` and `cargo doc` (all `--locked --all-features`) and
`cargo shear`:

- `bazel,desktop,web,tunnel,fuzz,boundary-example`: a CLI and server only
- `desktop`
- `web,tunnel`

Run it locally after committing (it archives `HEAD`):

```bash
scripts/template/strip-check.sh --no-test               # seconds
CARGO_TARGET_DIR=$PWD/target/strip scripts/template/strip-check.sh   # every preset, full
scripts/template/strip-check.sh desktop,fuzz            # one strip of your own
```
