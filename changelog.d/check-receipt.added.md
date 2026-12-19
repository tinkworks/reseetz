- `reseetz_receipt::check` signs and strictly verifies a check receipt: the result of one check run on
  your own machine (repository, the CI service's inputs digest, the check, its outcome, its time and its
  log's hash), so a CI service such as mek can reuse it instead of running the check again
  (docs/check-receipt.md).
