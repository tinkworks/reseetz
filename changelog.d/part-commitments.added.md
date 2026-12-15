- The proxy now writes version 3 receipts for Messages exchanges: the system prompt, each
  message, tool call, tool result and response block is its own salted commitment, so one part
  can be hidden or disclosed without breaking the signature. Exchanges that cannot be cut
  exactly (a truncated exchange, a non-JSON body, an unexpected stream shape) fall back to
  whole-body version 2 receipts in the same chain. `reseetz verify` prints each part's kind
  (system prompt, message, tool call, tool result, response block).
