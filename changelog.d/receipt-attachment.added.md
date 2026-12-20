- `reseetz_receipt::attach` binds receipts to one change: a small signed attachment names the
  repository, the exact commit and the digest of each receipt, and `verify` refuses a receipt moved to
  another commit or repository, a changed byte, a rebased or squashed commit, a missing attachment, two
  attachments, and any receipt set that is not exactly the signed one (docs/attachment.md).
- Receipt, check receipt and attachment parsers refuse a low-order signer key, which verifies a
  signature for any message; `attach::verify` takes the attacher keys the caller accepts.
