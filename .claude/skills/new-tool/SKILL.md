---
name: new-tool
description: Make a new small Rust command-line tool repository from the rust-build template, cut down to only what the tool needs, with its own AGENTS.md and README.md. Use when asked to create, scaffold or spin off a tool, CLI or repository from rust-build or "the template". Not for adding a subcommand or crate to rust-build itself.
---

# New tool from the template

`scaffold.py` does the mechanical part: it clones the template, runs `strip.py` and `init.py`, deletes
everything a one-binary tool doesn't need, and leaves 25 files that build, lint and pass. Its CI runs
repo-rules and lock-rules from the first commit, at the released versions this template pins. You do the
part that needs judgment: what the tool answers, its code, and its two documents.

## 1. Settle what it is

Write one sentence: the question it answers, for one target, in under a second. Then check:

- **Does a tool already do it?** If configuration of an existing one is enough, say so and stop.
- **Is the name free?** `gh api repos/OWNER/NAME` should give 404. Look at crates.io too, if it may be
  published.
- **What is "no answer"?** No match, nothing to read, a bad commit. It gets its own exit code, never 0.

## 2. Scaffold

```bash
.claude/skills/new-tool/scaffold.py --repo OWNER/NAME --about "One sentence." ~/path/NAME
```

It refuses a destination that exists. It makes one commit and no remote.

## 3. Build the smallest useful version

- One crate. Split a module out when it can be tested without I/O: the decision in its own file, git and
  files in `main.rs`.
- Add a dependency only when the code uses it, with `default-features = false`.
- `tests/cli.rs` runs the built binary, including each way to have no answer.
- Run it on rust-build before believing it.

Then cut again. Delete every file, flag, dependency and config entry that nothing uses. Don't add a server,
a workspace, a changelog or issue templates until something needs them. Releases come in step 6.

## 4. Write its documents

- **README.md**, for someone deciding whether to use it: what it does, a real example with its output, install,
  use, exit codes, limits. Only what works today.
- **AGENTS.md**, for whoever changes it next. Keep the scaffold's rules. Add a `Map` (a line per file, and the
  one property that must not break) and `Next` (what to build after this, in order).

## 5. Check, then publish

```bash
cargo fmt --check && cargo lint && cargo t && cargo deny check && typos && actionlint
```

Creating the repository publishes it, so do it only when the user asked for it. Default to private unless they
said public.

```bash
gh repo create OWNER/NAME --private --description "One sentence." --source ~/path/NAME --remote origin --push
gh run list -R OWNER/NAME
```

Wait for `ci` to go green and report what it did. Leave branch rules and secrets to the owner.

## 6. Release it

Once someone should install it, and the owner agrees:

```bash
.claude/skills/new-tool/releases.py add ~/path/NAME
```

This writes the two files every tool releases with: `RELEASING.md`, the instructions, and
`.github/workflows/release.yml`. In the same pull request, remove `publish = false` from `Cargo.toml` and link
`RELEASING.md` from the tool's `AGENTS.md`. Merging it releases the version in `Cargo.toml`, so the owner follows
"Setting up a new tool" in `RELEASING.md` from before the merge on. Then add the repository to `TOOLS` in
`releases.py`.

## Keeping it true

- `files/` holds what a new tool starts with. `{{...}}` is filled in by `scaffold.py`; versions and action pins
  come from the template's own `ci.yml` and `ci/tools.txt`, so never write one there.
- This template's `ci/tools.txt` and `ci/tools.sha256` are the one place the tools' versions and SHA-256s are
  pinned, released versions only. A new tool gets its own two files with the lines of the tools it runs
  (`PINNED` in `scaffold.py`), and `scripts/pinned-binary.sh` downloads and checks them. To bump one, change it
  here, then `releases.py pin DIR` copies the lines into a tool, for the tools its `ci/tools.txt` names. To
  start running another tool, add its line to that tool's `ci/tools.txt` and run `pin`.
- `releases.py table` reads every repository's main with `gh` and prints, for this template and each tool in
  `TOOLS`, the tools it uses (an older version than the latest release says so) and the ones it doesn't yet.
- A fix every tool needs goes in `files/` too, not only in the tool where you found it.
- Every tool releases the same way. Change `release/` here, copy it to each tool with `releases.py add`, and run
  `releases.py check`: it names every tool whose files differ.
- `scripts/template/new-tool-check.sh --build` runs `releases_test.py`, scaffolds a throwaway tool from the
  current commit, and runs its tests, repo-rules and lock-rules. The `Template` workflow runs it on main, and
  on a PR that changes this skill or `scripts/template/`.
