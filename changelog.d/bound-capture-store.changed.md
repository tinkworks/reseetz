- The proxy's in-memory capture store is bounded (1024 captures and 256 MiB by default, set when the
  store is made; bodies are shrunk to their length when stored, so the byte limit is real memory).
  When a capture does not fit, the store refuses it and every later one until the next take: the
  refused exchange is counted and logged without any request data, and still passes through
  unchanged. `take()` hands over the captures and, in the same step, how many exchanges were refused
  after them (`Taken::refused_after`), so a signer can tell a run with a gap from a complete one.
  The warning is logged for the first refusal after each take and then each time the count doubles.
