- The proxy's in-memory capture store is bounded (1024 captures and 256 MiB by default, set when the
  store is made). When it is full the newest exchange is not recorded, is counted and logged without
  any request data, and still passes through unchanged. Captures are handed over, and their memory
  freed, with `take()`.
