- `reseetz verify --chain` no longer stops at the first receipt that does not verify. It names each
  one with its sequence and reason (`skipped` in `--json`), checks the rest as a chain, and still
  exits with 1. A chain with such a file now prints the chain's JSON object instead of `error`.
- `reseetz proxy` says in its start-up line how many receipts it skipped because they do not verify,
  and which.
