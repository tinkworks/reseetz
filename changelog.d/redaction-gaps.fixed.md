- Redaction hides a part with a secret in JSON inside a string that was clipped or follows a stray quote, and one with
  a token that a stream splits over its events. A repeat of a found value that was clipped to 16 bytes or more is hidden
  too. An empty capture can be redacted. Lists made for the first version of the contract are refused (docs/erk.md).
