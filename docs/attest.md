# Pre-push attestations

The pre-push gate can sign what it checked, and PR CI can verify that signature. This is rank 1 of
the template's "PR CI in one second" design (deleted with its research notes): the only way a PR that changes code can get a
check without running the checks again. Today the `attest` job only reports what it found. Nothing
is skipped because of it, and main's CI still runs every job after the merge.

## What is signed

`scripts/prepush.sh --attest` checks out HEAD in a clean worktree under the git directory
(`.git/reseetz-attest/worktree`). There it runs the same change-aware plan as the plain gate, then signs
this statement with an Ed25519 key:

```text
reseetz-attest v1
key <SHA-256 over every (path, mode, blob id) of the commit's tree>
checks fmt,unsafe,shear,clippy,clippy-all-features,doc,test
tools <SHA-256 over the blob ids of ci/tools.txt and rust-toolchain.toml>
result pass
```

The worktree has no uncommitted, untracked or ignored files, so the checks see exactly the commit.
It keeps its own `target/`, so later runs build incrementally. The attestation, which is the
statement plus the signer's public key and the signature, is stored at `refs/attest/<commit sha>`.
To read one: `git show refs/attest/<sha>:attestation`.

## Set up signing

```bash
cargo run -p reseetz-attest -- keygen ~/.config/reseetz-attest/key.pk8   # prints "<public key> <your name>"
git config reseetz.attest true      # the pre-push hook (make hooks) now attests and publishes
```

The key file is created with mode 0600, and an existing file is never replaced. Use
`RESEETZ_ATTEST_KEY` to point the gate at a different file. Without the hook, run
`scripts/prepush.sh --attest --publish origin`. The ref is pushed only when the checks pass.

Your public key counts only once it is listed in [`ci/attest-signers.txt`](../ci/attest-signers.txt),
one `<public key hex> <name>` per line. You add it with a PR, which a reviewer checks. That PR changes
CI policy, so it runs full CI itself (see below).

## What PR CI checks

The `attest` job in `ci.yml` (`scripts/ci/attest.sh`) runs on every PR whose branch lives in this
repository. Forks never get the attested path. The job:

1. Says **not eligible** and stops for a release PR (`release/*`), or for a PR that changes
   workflows or CI policy: `.github/`, `ci/` (tool pins and the allowlist), `deny.toml`, the
   verifier (`crates/reseetz-attest`, `scripts/ci/`), how it is built (the root `Cargo.toml`,
   `Cargo.lock`, `.cargo/`, `rust-toolchain.toml`) or the gate's plan (`scripts/prepush.sh`).
2. Says **not attested** and stops when there is no `refs/attest/<head sha>`.
3. Otherwise it runs `reseetz-attest verify`. It reads the allowlist from the PR's **base**, so a PR can't
   add its own key. It recomputes the key and tools hash from the head's tree. It requires the
   checks to cover `scripts/prepush.sh --plan` for this PR's change. The job is red, saying which
   check failed, when any of these hold:
   - the signer is not listed;
   - the signature doesn't match;
   - the tree or the tool pins differ;
   - the gate reported a failure;
   - a required check is missing (for example, the gate ran `--quick`, or skipped a step because a
     tool was not installed).

## Limits

- A green means "the holder of a listed key says these checks passed on exactly this tree", and
  no more. A key holder can sign without running anything. Collaborators can already push to main,
  so this grants no one anything new. The new risk is honest mistakes, and main's coalesced run
  catches those.
- The key covers the PR's head tree, not the merge with the current base. A base that moved since
  the push is checked only after the merge, by main's CI.
- The verifier runs from the PR's own checkout, like every `pull_request` job. A PR that touches
  the verifier, or how it is built, gets no attested path, but the job is only as trustworthy as the
  PR's own CI. The webhook responder (#106) runs the verifier from trusted code.
- Who holds keys, one per person or per agent, and who reviews changes to the allowlist are owner
  decisions (#104). The allowlist is empty until then.
