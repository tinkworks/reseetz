# Bazel and grotz

A second way to build and test the workspace, next to Cargo. Bazel reuses the result of any
compile, lint or test whose inputs haven't changed, and [grotz](https://github.com/tinkworks/grotz), our
own build machine on Fly.io, shares those results between pull requests, main and your machine, and
runs the rest.

```bash
bazel test //...                    # every crate's unit tests, and the e2e suite
bazel test --config=clippy //...    # the same, plus clippy with warnings as errors
bazel test //crates/reseetz-core:unit    # one crate
```

`bazelisk` (or a `bazel` that reads `.bazelversion`) is the only thing to install.

## Using grotz

Put grotz's address and key in `user.bazelrc` at the repository root. Git ignores that file; never
commit either: whoever knows the address can wake the machine, and the key lets them build on it.

```
build:cache --remote_cache=grpcs://<app>.fly.dev
build:cache --remote_header=x-grotz-key=<key>
build:rbe --remote_executor=grpcs://<app>.fly.dev
```

| Flag | What it does |
| --- | --- |
| `--config=cache` | Builds here, sharing results through grotz's cache |
| `--config=rbe` | Builds and tests on grotz's x86_64 Linux machine |

grotz sleeps after 10 minutes without a build, and the first call wakes it, which takes a few seconds.
It has one worker with 16 cores, so `--config=rbe` uses `--jobs=32`, leaving room for uploads and downloads.

CI is `.github/workflows/bazel.yml`: one `bazel` check on every pull request and every commit on main,
with the address and key in the repository secrets `GROTZ_APP` and `GROTZ_KEY`. It isn't part of the
required `ci` check.

Between runs it keeps in GitHub's cache what Bazel fetches before it can start (the rules, the crates' sources, the
Rust toolchain), about 700 MB, and it hides the runner's Swift compiler, which a rule nothing here uses asks about for
23 s. In tinkworks/rust-build that took the job from 84 s to 27 s when little had changed (2026-12-26).

A pull request from a fork gets no secrets, so its `bazel` check builds on GitHub's runner without the
shared cache, and can't write to it.

## Is it faster?

On a 4 vCPU machine (the template measured it; its rows are deleted), without remote machines, and with
Cargo set up as in CI (not incremental). A plain `cargo t` on your own machine is incremental, so
Bazel gains less there:

- **Lint: no.** Cargo is faster in every case, and by about 5 times on a new machine after an edit.
- **Tests on a warm machine: yes**, 2.2 s against 4.8 s after editing `reseetz`.
- **Tests on a new machine: it depends.** Faster when nothing changed, about the same after an
  `reseetz` edit, slower after an `reseetz-core` edit.
- **Release build:** about the same after an edit on a warm machine, slower from nothing.
- **Memory and disk:** the background server holds about 630 MB, and the build state takes 3 to 7
  times the disk.

So Cargo stays the required check, and Bazel runs beside it.

## What it covers

Every workspace crate with its default features: libraries, the
`reseetz` binary, unit tests, clippy and the e2e suite. Cargo is still the only one that covers:

- the release scripts' and license e2e tests, which need the host's `cargo`, `python3` or a git
  checkout;
- optional features, macOS and Windows;
- releases. A Bazel-built `reseetz` reports version 0.0.0.

## Changing things

- **A dependency:** edit `Cargo.toml` as usual. Bazel reads `Cargo.toml` and `Cargo.lock`, so
  third-party crates need nothing else. A dependency on another workspace crate also goes in the
  crate's `BUILD.bazel`.
- **A new crate:** add its `Cargo.toml` to `MODULE.bazel`, a `BUILD.bazel` that calls
  `reseetz_library` (`bazel/crate.bzl`), and its `:repo_files` to the root `BUILD.bazel`.
- **The toolchain:** `MODULE.bazel` and `rust-toolchain.toml` name the same version.

The e2e test `bazel_names_every_crate_and_the_pinned_toolchain` fails when a crate or the toolchain
version is missing.

`MODULE.bazel.lock` isn't committed: it would change with every `Cargo.lock` update, and
`Cargo.lock` already pins the crates.
