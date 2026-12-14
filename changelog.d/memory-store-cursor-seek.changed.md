- The in-memory user store finds a page's cursor by binary search instead of scanning to it: a
  page near the end of 500,000 users went from 0.92 ms to 0.13 ms
  ([O5, O6](docs/benchmarks.md#where-an-operations-time-goes)).
