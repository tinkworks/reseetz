- Redaction hides a secret in JSON inside a string that was clipped or follows a stray quote, a token that a stream
  splits over its events, and a clipped repeat of a found value. A secret in the request path is an error. Lists for
  the first version of the contract are refused (docs/erk.md).
- The proxy's log no longer holds the parts of a request path that are not API route words, and the `Debug` output of a
  capture has the lengths of its bodies, not the bodies.
