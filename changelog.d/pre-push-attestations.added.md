- The pre-push gate can sign what it checked: `scripts/prepush.sh --attest` runs the checks in a
  clean worktree of HEAD and stores a signed `(tree key, checks, tools, result)` statement at
  `refs/attest/<sha>`. PR CI's new `attest` job verifies it against the signer allowlist in
  `ci/attest-signers.txt` (docs/attest.md).
