- Dev builds use 16 codegen units for the workspace's own crates instead of 256: an edit in
  `reseetz-core` rebuilds the tests faster ([B8](docs/benchmarks.md#build-loop)).
  `scripts/bench-variants.sh` compares build settings that way: a fresh target dir per variant,
  alternated rounds, medians and the host's load.
