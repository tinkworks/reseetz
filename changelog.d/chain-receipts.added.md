- The proxy now writes chained (version 2) receipts: each carries its sequence number, the hash of
  the previous receipt, and how many exchanges the capture store refused since it, so a dropped
  exchange shows inside a chain.
- `reseetz verify --chain <dir>` verifies a directory's receipts as one chain and reports a
  missing, repeated or reordered receipt and each recorded refusal gap.
