#!/usr/bin/env python3
"""Strips the template down to the components a project needs (docs/strip.md).

    scripts/template/strip.py --drop desktop,web [--dry-run]   remove components
    scripts/template/strip.py --drop desktop,web --check       verify nothing of them is left
    scripts/template/strip.py --list                           components and what they remove

A component owns three kinds of things, declared once in COMPONENTS below:

- paths: files and directories deleted whole;
- marked lines in shared files: a line holding `strip:<component>` is removed, and a block from a
  line holding `strip:<component> begin` to one holding `strip:<component> end` is removed with
  both marker lines. Blocks nest. The marker sits in the file's own comment syntax
  (`// strip:tunnel` in Rust, `# strip:web` in TOML, YAML, shell and Makefiles,
  `<!-- strip:desktop begin -->` in Markdown), so the full template behaves as if it weren't there;
- edits: exact text replaced in one file, for prose and code blocks where a marker would show.

Kept components keep their markers, so a later strip still works, and a second run with the same
components changes nothing. After removing, it re-locks the Cargo workspaces whose manifests
changed (`cargo update --workspace`, which only drops packages nothing uses) and runs
`cargo fmt --all`. `--check` changes nothing: it fails when a dropped component's paths, markers
or edits are still there, or when a file outside the history (CHANGELOG, research notes,
benchmark records) still mentions it.
"""

import argparse
import dataclasses
import os
import re
import shutil
import subprocess
import sys


@dataclasses.dataclass(frozen=True)
class Edit:
    """Replace `old` with `new` in `path`. Applied when `old` is there; once applied, `old` is gone,
    so a second run skips it. `--check` fails while `old` is still in the file."""

    path: str
    old: str
    new: str = ""
    # Replace every occurrence; otherwise `old` must occur exactly once.
    every: bool = False
    # An alternative wording, there only once these components were stripped first. Every other
    # edit must match on its own (strip_test.py checks both).
    after: tuple = ()


@dataclasses.dataclass(frozen=True)
class Component:
    summary: str
    # Deleted whole: directories and files, relative to the repository root.
    paths: tuple = ()
    edits: tuple = ()
    # Patterns (Python regexes) that mean a file still refers to the component.
    leftovers: tuple = ()
    # Components that must be dropped too: a kept component that needs a dropped one is refused.
    needs: tuple = ()


def line(path, text):
    """An edit that removes one whole line (`text` without its newline)."""
    return Edit(path, text + "\n")


COMPONENTS = {
    "bazel": Component(
        summary="the Bazel build and its CI (MODULE.bazel, BUILD files, bazel/, "
        ".github/workflows/bazel.yml) and docs/bazel.md; Cargo is untouched",
        paths=(
            ".bazelignore",
            ".bazelrc",
            ".bazelversion",
            "BUILD.bazel",
            "MODULE.bazel",
            "bazel",
            ".github/workflows/bazel.yml",
            "docs/bazel.md",
            "tools/ci-spikes/scripts/bazel-bench.py",
            "apps/reseetz/BUILD.bazel",
            "crates/reseetz-attest/BUILD.bazel",
            "crates/reseetz-boundary-example/BUILD.bazel",
            "crates/reseetz-classify/BUILD.bazel",
            "crates/reseetz-client/BUILD.bazel",
            "crates/reseetz-core/BUILD.bazel",
            "crates/reseetz-db/BUILD.bazel",
            "crates/reseetz-jobs/BUILD.bazel",
            "crates/reseetz-server/BUILD.bazel",
            "crates/reseetz-telemetry/BUILD.bazel",
            "crates/reseetz-testkit/BUILD.bazel",
            "crates/reseetz-tls/BUILD.bazel",
            "crates/reseetz-tokens/BUILD.bazel",
            "crates/reseetz-tunnel/BUILD.bazel",
            "crates/reseetz-web/BUILD.bazel",
        ),
        edits=(
            Edit(
                "apps/reseetz/tests/e2e.rs",
                "    // Absolute: Bazel sets a path relative to the test's directory, and the release tests change it.\n"
                "    std::path::absolute(&manifest).expect(\"an absolute manifest dir\").join(\"../..\")\n",
                "    std::path::Path::new(&manifest).join(\"../..\")\n",
            ),
        ),
        leftovers=(r"(?i)\bbazel", r"(?i)buildbuddy"),
    ),
    "boundary-example": Component(
        summary="crates/reseetz-boundary-example (the compiled unsafe-boundary example) and the Miri "
        "workflow that tests it; scripts/check-unsafe.sh then allows `unsafe` nowhere",
        paths=(
            "crates/reseetz-boundary-example",
            ".github/workflows/miri.yml",
        ),
        edits=(
            Edit("AGENTS.md", " and run its tests\nunder Miri (`.github/workflows/miri.yml`).", " and run its tests\nunder Miri."),
            Edit(
                "AGENTS.md",
                "To add one, follow `docs/unsafe-boundaries.md`.\n",
                "None yet; to add one, follow `docs/unsafe-boundaries.md`.\n",
            ),
            Edit(
                "docs/unsafe-boundaries.md",
                "`crates/reseetz-boundary-example` is the compiled example.\n",
                "There is none yet; the template's example was stripped (docs/strip.md).\n",
            ),
            Edit(
                "docs/unsafe-boundaries.md",
                "and add the crate to\n   `.github/workflows/miri.yml` (its `paths` filter and `-p` list).",
                "and run its tests under\n   Miri in CI: a workflow that runs `cargo +nightly miri test --locked -p <crate>` when the\n   crate changes, and nightly.",
            ),
            Edit("docs/ci.md", " `miri`: `miri`.", ""),
            Edit("docs/ci.md", " `miri`,", ""),
            line("scripts/ci/dispatch.sh", "#               miri    miri"),
        ),
        leftovers=(
            r"reseetz-boundary-example",
            r"reseetz_boundary_example",
            r"miri\.yml",
            r"dispatch\.sh miri|`miri`",
        ),
    ),
    "desktop": Component(
        summary="the Rune desktop app (desktop/, its own workspace), its workflow, its release "
        "jobs and packaging scripts, Makefile and bacon targets",
        paths=(
            "desktop",
            ".github/workflows/desktop.yml",
            "scripts/release/package-desktop.sh",
            "scripts/release/smoke-desktop.sh",
        ),
        edits=(
            Edit("scripts/cloud-env-setup.sh", " [--no-warm] [--desktop]", " [--no-warm]"),
            Edit("scripts/cloud-env-setup.sh", "warm=true desktop=false", "warm=true"),
            Edit("docs/development.md", ", `git`, `curl`, and `--desktop` adds Rune's\n  Wayland libraries;", ", `git` and `curl`;"),
            Edit("AGENTS.md", ", and a Rune desktop app.", "."),
            Edit(
                "AGENTS.md",
                "- `desktop/` is a separate workspace. Bump the Rune `rev` and every `[patch.crates-io]` entry\n"
                "  together. After changing root dependencies, run `cd desktop && cargo check` and commit\n"
                "  `desktop/Cargo.lock`.\n",
            ),
            line("AGENTS.md", "cd desktop && cargo test     # Rune headless view tests"),
            line("AGENTS.md", "- `desktop/` — Rune app: `backend.rs` (network on a shared tokio runtime), `view.rs`, `main.rs` (state, actions, poll, tests)."),
            Edit("README.md", ", a TLS tunnel, and a\n[Rune](https://github.com/anomalyco/rune) desktop app.", " and a TLS tunnel."),
            Edit("README.md", ", and a\n[Rune](https://github.com/anomalyco/rune) desktop app.", ".", after=("tunnel",)),
            Edit("README.md", "TLS everywhere, HTTP/2.", "TLS everywhere and HTTP/2.", after=("tunnel",)),
            line("README.md", "cd desktop && cargo run                                   # desktop app (starts an embedded server)"),
            line("README.md", "cd desktop && cargo run -- --snap panel.png --scene demo  # render it headless"),
            Edit("README.md", "(t: tests, c: clippy, d: desktop)", "(t: tests, c: clippy)"),
            Edit(
                "README.md",
                "- **Desktop is its own workspace.** Rune is a 259 MB git dependency once fetched\n"
                "  ([S1](docs/benchmarks.md#sizes)), with a GPU stack. Excluding `desktop/` means root\n"
                "  `cargo check`/`test` never fetch it, resolve it, or feature-unify the shared crates against it.\n",
            ),
            Edit(
                "README.md",
                " The desktop workflow builds nightly on macOS, Linux and Windows, and only\n"
                "when something it depends on changed since the last successful nightly (or on demand).",
            ),
            Edit("README.md", "`reseetz_client::loadgen`, and the desktop app's load card", "`reseetz_client::loadgen`"),
            Edit("README.md", "`reseetz admin`, and the desktop app (traffic, health, embedded server)", "`reseetz admin`"),
            Edit("README.md", "- **Gates:** `desktop/Cargo.toml` must match `workspace.package.version`, the commit must be on\n  `main`,", "- **Gates:** the commit must be on `main`,"),
            line("README.md", "- **Desktop app:** a macOS `.app` (ad-hoc signed), a Linux tar.gz and a Windows zip."),
            Edit(
                "README.md",
                "3. Optional repository variables: `RELEASE_DESKTOP=false` skips the desktop app,\n   `HOMEBREW_TAP=false` skips the tap.",
                "3. Optional repository variable: `HOMEBREW_TAP=false` skips the tap.",
            ),
            Edit("crates/reseetz-core/src/lib.rs", "the server, client, CLI and desktop app.", "the server, client and CLI."),
            Edit("crates/reseetz-server/src/store.rs", "//! tests, demos and the desktop app's embedded server.", "//! tests and demos."),
            Edit("apps/reseetz/tests/e2e.rs", "this checkout's Cargo.toml (and desktop/Cargo.toml) plus", "this checkout's Cargo.toml plus"),
            Edit("changelog.d/README.md", ", `desktop/src/`", ""),
            Edit(
                "docs/development.md",
                "The desktop workspace builds into its own `desktop/target/`: 626 MB after\n"
                "`cd desktop && cargo check --all-targets` ([S5](benchmarks.md#sizes)). A worktree that has run\n"
                "the root tests, a release build and a desktop check holds 2.33 GB of build output (S4 + S5), none\n"
                "of it shared with another worktree.\n\n",
            ),
            Edit("docs/development.md", "Bump them together, with Rune's toolchain (`desktop/`). Dependabot's", "Bump them together. Dependabot's"),
            Edit(
                "scripts/release/notes.sh",
                "The desktop app (\\`reseetz-desktop-*\\`) is ad-hoc signed on macOS: after unzipping, run\n"
                "\\`xattr -dr com.apple.quarantine reseetz.app\\`. On Linux it needs \\`libxkbcommon-x11-0\\`,\n"
                "\\`libwayland-client0\\` and a Vulkan driver. musl builds",
                "musl builds",
            ),
        ),
        leftovers=(
            r"desktop/",
            r"reseetz-desktop",
            r"desktop\.yml",
            r"RELEASE_DESKTOP",
            r"(?i)\bdesktop (app|workspace|crate|check|version)",
            r"\bRune\b",
        ),
    ),
    "fuzz": Component(
        summary="fuzz/ (cargo-fuzz targets, its own workspace on nightly), the Fuzz workflow and "
        "docs/fuzzing.md",
        paths=(
            "fuzz",
            ".github/workflows/fuzz.yml",
            "docs/fuzzing.md",
        ),
        edits=(
            line("AGENTS.md", "- `fuzz/` — cargo-fuzz targets for the network parsers: own workspace, pinned nightly (docs/fuzzing.md)."),
            Edit("crates/reseetz-tunnel/src/target.rs", "// Found by the `tunnel_path` fuzz target: ", "// Found by fuzzing: "),
        ),
        leftovers=(
            r"fuzz/",
            r"fuzzing\.md",
            r"fuzz\.yml",
            r"cargo-fuzz",
            r"(?i)\bfuzz (target|workflow)",
        ),
    ),
    "tunnel": Component(
        summary="crates/reseetz-tunnel, `reseetz tunnel`, its e2e tests, metrics families and docs, and the "
        "fuzz targets for its parsers (tunnel_path, allow_rules) when fuzz/ stays",
        paths=(
            "crates/reseetz-tunnel",
            "apps/reseetz/src/cmd/tunnel.rs",
            "fuzz/fuzz_targets/tunnel_path.rs",
            "fuzz/fuzz_targets/allow_rules.rs",
        ),
        edits=(
            Edit("AGENTS.md", ", TLS tunnel", ""),
            Edit("AGENTS.md", "`#![deny(clippy::arithmetic_side_effects)]`\n  (`reseetz_tunnel::target`) and uses", "`#![deny(clippy::arithmetic_side_effects)]` and\n  uses"),
            line("AGENTS.md", "- `crates/reseetz-tunnel` — TLS tunnel server/client: raw 1:1 and HTTP/2-multiplexed modes (`server.rs`, `client.rs`), target allowlist (`allow.rs`), stream path codec (`target.rs`), relay + idle timeout (`io.rs`)."),
            Edit("Cargo.toml", '"tls", "tunnel", "server"', '"tls", "server"'),
            Edit("apps/reseetz/Cargo.toml", "load generator, TLS tunnel, certs", "load generator, certs"),
            Edit("apps/reseetz/README.md", "load generator, TLS tunnel, certs", "load generator, certs"),
            Edit("apps/reseetz/src/main.rs", "load generator, TLS tunnel", "load generator"),
            Edit("crates/reseetz-server/src/api.rs", "/// aren't the API server, such as `reseetz tunnel --metrics-addr`.", "/// aren't the API server."),
            Edit("crates/reseetz-telemetry/src/lib.rs", "with the HTTP, WebSocket and tunnel\n//!   families the server and tunnel record into,", "with the HTTP and WebSocket\n//!   families the server records into,"),
            Edit("crates/reseetz-tls/Cargo.toml", "for servers, clients and tunnels;", "for servers and clients;"),
            Edit("crates/reseetz-tls/README.md", "for servers, clients and tunnels;", "for servers and clients;"),
            Edit("crates/reseetz-tls/src/lib.rs", "; empty for raw tunnels).", "; empty for none)."),
            Edit("README.md", ", a TLS tunnel", ""),
            Edit("README.md", "HTTP/2 and a TLS tunnel.", "HTTP/2.", after=("desktop",)),
            Edit("README.md", "TLS everywhere, HTTP/2.", "TLS everywhere and HTTP/2.", after=("desktop",)),
            Edit("README.md", "`loadgen`, `tunnel server|client`, `cert`", "`loadgen`, `cert`"),
            line("README.md", "cargo run -p reseetz -- tunnel server --listen :9443 --upstream 127.0.0.1:8080 --cert certs/cert.pem --key certs/key.pem"),
            line("README.md", "cargo run -p reseetz -- tunnel client --listen 127.0.0.1:9000 --remote 127.0.0.1:9443 --ca certs/cert.pem"),
            Edit("README.md", "`reseetz-tls`, `reseetz-tunnel`, HTTP/2", "`reseetz-tls`, HTTP/2"),
            Edit("docs/development.md", "  (`reseetz-tunnel` `target`, `reseetz-core` `paginator`), a rule agrees with a naive reference\n  (`reseetz-tunnel` `allow`), a computation", "  (`reseetz-core` `paginator`), a computation"),
            Edit(
                "docs/development.md",
                "A model over real sockets (the tunnel's\n`sockets` module: an HTTP/2 tunnel and a counting echo upstream) costs tens of milliseconds a case,\nso it is named outside",
                "A model over real sockets (a `sockets`\nmodule) costs tens of milliseconds a case, so it is named outside",
            ),
            Edit(
                "docs/fuzzing.md",
                " The first run of `tunnel_path` found one: `%5Bz` decoded to the host\n"
                "`[z`, which encoded back as `z` (`reseetz_tunnel::target`, test `a_bracket_in_a_decoded_host_is_refused`).",
            ),
            Edit("docs/timing-tests.md", "\nThe tunnel tests (`reseetz_tunnel` unit tests and `settle` in `apps/reseetz/tests/e2e.rs`) wait for\nconnections to close the same way.\n"),
            Edit("scripts/release/update-brew-formula.sh", "load generator and TLS tunnel (reseetz)", "and load generator (reseetz)"),
        ),
        leftovers=(
            r"reseetz-tunnel",
            r"reseetz_tunnel",
            r"(?i)\btunnel",
            r"tunnel_path|allow_rules",
        ),
    ),
    "web": Component(
        summary="the web UI (web/, crates/reseetz-web, the `web` feature, the ts-rs `ts` features), "
        "its workflow, its release and Docker build stages, Makefile targets",
        paths=(
            "web",
            "crates/reseetz-web",
            ".github/workflows/web.yml",
        ),
        edits=(
            Edit("docs/development.md", "shellcheck, bun and cargo-binstall itself", "shellcheck and cargo-binstall itself"),
            Edit("docs/development.md", "(cargo-binstall, shellcheck, bun)", "(cargo-binstall, shellcheck)"),
            Edit(
                "AGENTS.md",
                "- Web: schedule through `Timer` (`web/src/lib/timer.ts`), never bare `setTimeout`; pages take the\n"
                "  `ApiClient` interface, and tests use `test/fakes` instead of mocking libraries. After changing a\n"
                "  serialized DTO, run `make types` and commit `web/src/api/gen`. Add shadcn components with\n"
                "  `bunx shadcn add <name>` (the project is initialized with `-b radix`).\n",
            ),
            line("AGENTS.md", "make web-test                # web: lint, types, unit tests + coverage gate, knip, build (bun)"),
            line("AGENTS.md", "make web-e2e                 # web: Playwright + axe against reseetz serve --features web"),
            line("AGENTS.md", "- `crates/reseetz-web` — embeds `web/dist` (feature `web` on `apps/reseetz`); `reseetz_server::router_with_fallback` mounts it."),
            Edit(
                "AGENTS.md",
                "- `web/` — TypeScript SPA (bun 1.4.5): `src/routes/` (TanStack file routes), `src/api/` (client behind\n"
                "  an `ApiClient` interface; `gen/` is ts-rs output, never hand-edited), `src/components/ui/` (vendored\n"
                "  shadcn, `-b radix`), `test/` (bun:test + fakes), `e2e/` (Playwright + axe against `reseetz serve`).\n",
            ),
            Edit("README.md", "`valkey`, `web`; what releases", "`valkey`; what releases"),
            Edit("README.md", " (web UI included):", ":"),
            Edit("README.md", "docs- or web-only PRs skip", "docs-only PRs skip"),
            Edit(
                "README.md",
                " `reseetz-web` embeds\n"
                "  `web/dist` in a checkout; for the packaged crate the release copies the built UI into the\n"
                "  crate's gitignored `dist/`, which its `include` packages, so a published `reseetz-web` serves the UI.\n"
                "  cargo counts that copy as uncommitted, so `publish.sh` passes `--allow-dirty` only after\n"
                "  checking that git shows no modified or untracked file.",
            ),
            line("CONTRIBUTING.md", "- Web UI: bun, at the version in `web/package.json` `packageManager`."),
            Edit("CONTRIBUTING.md", ", plus `make web-test` if you touched `web/`", ""),
            Edit(".github/pull_request_template.md", " `make web-test`,", ""),
            Edit(".github/workflows/release.yml", "TLS, WebSockets, web UI", "TLS, WebSockets"),
            Edit("apps/reseetz/Cargo.toml", " (what `--features web` mounts)", ""),
            Edit("apps/reseetz/tests/e2e.rs", "    // What `reseetz serve --features web` mounts: here a stand-in for the embedded UI.\n", "    // A stand-in for an app mounted behind the API (a single-page UI, say).\n"),
            Edit("apps/reseetz/tests/e2e.rs", "// reseetz-web packages the release's copy of web/dist from its gitignored dist/, which cargo counts as\n// uncommitted.", "// A crate can package a generated, gitignored file, which cargo counts as uncommitted."),
            Edit("changelog.d/README.md", ", `web/src/`", ""),
            Edit("ci/Dockerfile", ", Valkey and the web UI.", " and Valkey."),
            Edit("AGENTS.md", ", the TS\n  types (`make types`).", "."),
            Edit("scripts/lint.sh", "isn't Rust or the web UI:", "isn't Rust:"),
            Edit("crates/reseetz-server/src/api.rs", " This is how `reseetz serve --features web` mounts the\n/// embedded web UI.", ""),
            Edit("docs/ci.md", "a docs- or web-only PR", "a docs-only PR"),
            Edit("docs/ci.md", " `web`: `web`, `e2e`.", ""),
            Edit("docs/ci.md", " `web`,", ""),
            Edit("scripts/release/publish.sh", "(reseetz-web's dist/, the release's copy of web/dist)", "(a crate's generated dist/, say)"),
            line("scripts/ci/dispatch.sh", "#               web     web,e2e"),
            Edit(".github/workflows/ci.yml", "# Docs- or web-only PR:", "# Docs-only PR:", every=True),
            Edit(".github/workflows/hosts.yml", "# Docs- or web-only PR,", "# Docs-only PR,"),
            # Generated by waaagh's routines.sh, which lists the workflows that exist.
            Edit(".github/workflows/ci-tick.yml", '"Release","Web"]', '"Release"]'),
        ),
        leftovers=(
            r"reseetz-web",
            r"reseetz_web",
            r"(?<![\w.-])web/",
            r"web\.yml",
            r"web-dist",
            r"\bbunx?\b",
            r"feature = \"web\"|features web",
            r"ts-rs|ts_rs|feature = \"ts\"",
            r"(?i)\bweb ui\b|web-only",
            r'"Web"',
            r"make (web|types|serve-web)",
        ),
    ),
}

# Not scanned for markers or leftovers: the strip tool and its docs name every component, and
# history (changelog, research notes, dated benchmark rows) describes the template as it was.
SKIP_FILES = {
    "CHANGELOG.md",
    "docs/benchmarks.md",
    "docs/benchmarks-pending.md",
    "docs/strip.md",
    "docs/template.md",
}
SKIP_PREFIXES = (
    "changelog.d/",
    "docs/research/",
    "scripts/template/",
    "tools/",
)
# Scanned all the same: describes the current tree, not its history.
NOT_SKIPPED = {"changelog.d/README.md"}
SKIP_DIRS = {".git", ".claude", "target", "node_modules"}
# Lockfiles are regenerated, not edited.
SKIP_SUFFIXES = (".lock",)

# `begin`/`end` only as a word of its own: `# strip:web end-to-end tests` is a line marker.
MARKER = re.compile(r"strip:([a-z][a-z0-9-]*)(?:\s+(begin|end)(?=\s|$))?")


class StripError(Exception):
    pass


def parse_components(spec, table):
    names = [n.strip() for n in spec.split(",") if n.strip()]
    unknown = [n for n in names if n not in table]
    if unknown:
        raise StripError(f"unknown component(s): {', '.join(unknown)} (known: {', '.join(sorted(table))})")
    if not names:
        raise StripError("--drop needs at least one component")
    return sorted(set(names))


def check_needs(dropped, table):
    """Refuses a drop that leaves a kept component without one it needs."""
    problems = []
    for name, comp in sorted(table.items()):
        if name in dropped:
            continue
        for need in comp.needs:
            if need in dropped:
                problems.append(f"{name} needs {need}: drop {name} too, or keep {need}")
    if problems:
        raise StripError("refused:\n  " + "\n  ".join(problems))


def strip_markers(text, dropped, known, where):
    """Returns `text` without the lines and blocks marked for `dropped`. Raises on a marker for an
    unknown component or an unbalanced block."""
    out = []
    stack = []  # (component, line number) of open blocks
    for n, ln in enumerate(text.splitlines(keepends=True), 1):
        marks = MARKER.findall(ln)
        removed_block = any(c in dropped for c, _ in stack)
        drop_line = False
        for comp, kind in marks:
            if comp not in known:
                raise StripError(f"{where}:{n}: marker for unknown component {comp!r}")
            if kind == "begin":
                if len(marks) != 1:
                    raise StripError(f"{where}:{n}: a begin marker must be alone on its line")
                stack.append((comp, n))
                drop_line = drop_line or comp in dropped
            elif kind == "end":
                if len(marks) != 1:
                    raise StripError(f"{where}:{n}: an end marker must be alone on its line")
                if not stack or stack[-1][0] != comp:
                    open_ = f"{stack[-1][0]} (line {stack[-1][1]})" if stack else "nothing"
                    raise StripError(f"{where}:{n}: end of {comp} closes {open_}")
                stack.pop()
                drop_line = drop_line or comp in dropped
            else:
                drop_line = drop_line or comp in dropped
        if not (removed_block or drop_line):
            out.append(ln)
    if stack:
        comp, n = stack[-1]
        raise StripError(f"{where}:{n}: strip:{comp} begin has no end")
    return "".join(out)


def all_files(root):
    """In a git checkout, its tracked and untracked-but-not-ignored files: never build output,
    nested worktrees or anything else .gitignore names. Elsewhere (an exported copy), every file."""
    if os.path.isdir(os.path.join(root, ".git")) or os.path.isfile(os.path.join(root, ".git")):
        out = subprocess.run(
            ["git", "-C", root, "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
            capture_output=True,
            check=True,
        ).stdout.decode()
        for rel in sorted(set(filter(None, out.split("\0")))):
            if rel.split("/", 1)[0] not in SKIP_DIRS and os.path.isfile(os.path.join(root, rel)):
                yield rel
        return
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        for name in sorted(filenames):
            yield os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/")


def text_files(root):
    """Repository-relative paths of the files markers and leftovers are looked for in."""
    for rel in all_files(root):
        skipped = rel in SKIP_FILES or rel.startswith(SKIP_PREFIXES) or rel.endswith(SKIP_SUFFIXES)
        if skipped and rel not in NOT_SKIPPED:
            continue
        yield rel


def read_text(root, rel):
    try:
        with open(os.path.join(root, rel), encoding="utf-8", newline="") as f:
            return f.read()
    except (UnicodeDecodeError, OSError):
        return None


def under(rel, paths):
    return any(rel == p or rel.startswith(p + "/") for p in paths)


@dataclasses.dataclass
class Plan:
    deletes: list
    rewrites: dict  # rel -> new text
    # (component, Edit) whose `old` was not there.
    unmatched: list = dataclasses.field(default_factory=list)


def plan(root, dropped, table):
    paths = [p for c in dropped for p in table[c].paths]
    existing = {p for p in paths if os.path.lexists(os.path.join(root, p))}
    # A path inside another deleted one goes with it.
    deletes = sorted(p for p in existing if not any(p.startswith(q + "/") for q in existing))
    rewrites = {}
    unmatched = []
    for rel in text_files(root):
        if under(rel, paths):
            continue
        text = read_text(root, rel)
        if text is None or "strip:" not in text:
            continue
        new = strip_markers(text, set(dropped), table, rel)
        if new != text:
            rewrites[rel] = new
    for c in dropped:
        for e in table[c].edits:
            if under(e.path, paths):
                continue
            text = rewrites.get(e.path)
            if text is None:
                text = read_text(root, e.path)
            if text is None or e.old not in text:
                unmatched.append((c, e))
                continue
            if text.count(e.old) != 1 and not e.every:
                raise StripError(f"{e.path}: edit of {c} matches {text.count(e.old)} places: {e.old!r}")
            rewrites[e.path] = text.replace(e.old, e.new)
    return Plan(deletes, rewrites, unmatched)


def apply(root, p):
    for rel in p.deletes:
        full = os.path.join(root, rel)
        if os.path.isdir(full) and not os.path.islink(full):
            shutil.rmtree(full)
        else:
            os.remove(full)
    for rel, text in sorted(p.rewrites.items()):
        with open(os.path.join(root, rel), "w", encoding="utf-8", newline="") as f:
            f.write(text)


def run(cmd, root):
    print("+ " + " ".join(cmd), flush=True)
    subprocess.run(cmd, cwd=root, check=True)


def cargo_after(root, p):
    """Re-locks the workspaces whose manifests changed and formats the root workspace."""
    touched = set(p.deletes) | set(p.rewrites)
    rust = any(t.endswith((".rs", "Cargo.toml")) or t.startswith(("crates/", "apps/")) for t in touched)
    if rust and os.path.exists(os.path.join(root, "Cargo.toml")):
        run(["cargo", "update", "--workspace", "--quiet"], root)
        run(["cargo", "fmt", "--all"], root)
    if "fuzz/Cargo.toml" in p.rewrites and os.path.exists(os.path.join(root, "fuzz/Cargo.toml")):
        run(["cargo", "update", "--workspace", "--quiet", "--manifest-path", "fuzz/Cargo.toml"], root)


def leftovers(root, dropped, table):
    """`file:line: text` for every mention of a dropped component outside the skipped files."""
    hits = []
    pats = [(c, re.compile(r)) for c in dropped for r in table[c].leftovers]
    for rel in text_files(root):
        text = read_text(root, rel)
        if text is None:
            continue
        for n, ln in enumerate(text.splitlines(), 1):
            for c, pat in pats:
                if pat.search(ln):
                    hits.append(f"{rel}:{n}: [{c}] {ln.strip()[:160]}")
                    break
    return hits


def check(root, dropped, table):
    problems = []
    p = plan(root, dropped, table)
    problems += [f"{d}: still there" for d in p.deletes]
    problems += [f"{rel}: has markers or edits of a dropped component" for rel in sorted(p.rewrites)]
    problems += leftovers(root, dropped, table)
    return problems


def describe(p):
    for rel in p.deletes:
        print(f"delete  {rel}")
    for rel in sorted(p.rewrites):
        print(f"rewrite {rel}")


def main(argv=None, table=None):
    table = COMPONENTS if table is None else table
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0], formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--drop", help="comma-separated components to remove")
    ap.add_argument("--dry-run", action="store_true", help="print what would change; change nothing")
    ap.add_argument("--check", action="store_true", help="fail if anything of the dropped components is left")
    ap.add_argument("--list", action="store_true", help="list the components")
    ap.add_argument("--no-cargo", action="store_true", help="skip re-locking and cargo fmt")
    ap.add_argument("--root", default=os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".."), help=argparse.SUPPRESS)
    a = ap.parse_args(argv)
    root = os.path.abspath(a.root)

    if a.list:
        for name, comp in sorted(table.items()):
            needs = f" (needs {', '.join(comp.needs)})" if comp.needs else ""
            print(f"{name}{needs}\n    {comp.summary}")
        return 0
    if not a.drop:
        ap.error("--drop is required (or --list)")
    try:
        dropped = parse_components(a.drop, table)
        check_needs(set(dropped), table)
        if a.check:
            problems = check(root, dropped, table)
            for prob in problems:
                print(prob, file=sys.stderr)
            if problems:
                print(f"strip: {len(problems)} leftover(s) of {', '.join(dropped)}", file=sys.stderr)
                return 1
            print(f"strip: nothing of {', '.join(dropped)} is left")
            return 0
        p = plan(root, dropped, table)
    except StripError as e:
        print(f"strip: {e}", file=sys.stderr)
        return 2
    if not p.deletes and not p.rewrites:
        print(f"strip: nothing to do for {', '.join(dropped)}")
        return 0
    describe(p)
    if a.dry_run:
        print("strip: dry run, nothing changed")
        return 0
    apply(root, p)
    if not a.no_cargo:
        cargo_after(root, p)
    print(f"strip: dropped {', '.join(dropped)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
