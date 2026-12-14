- `scripts/profile-op.sh`: where an operation's time goes. It seeds `reseetz serve` with production-sized
  state, times the operation (median, p90), samples the server with `perf` and splits the samples
  into categories (kernel, hyper, routing, store, …) from `scripts/profile/categories.tsv`
  ([O1–O7](docs/benchmarks.md#where-an-operations-time-goes)).
