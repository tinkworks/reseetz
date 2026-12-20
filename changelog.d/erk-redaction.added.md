- `reseetz_receipt::redact` applies an erk redaction list to a capture. erk scans each part as it is and as decoded
  text, so a secret behind JSON escapes is found. A part with a finding, or that repeats a value found in another
  part, is hidden; any doubt is an error, never a partial result (docs/erk.md).
