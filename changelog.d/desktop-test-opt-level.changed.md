- Desktop: `cargo test` and the CI desktop job (`ci` profile) build dependencies at
  `opt-level = 0`; `cargo build`/`run` keep opt-level 2. A clean desktop test build takes 75 s
  instead of 264 s on a 4-vCPU VM ([B6](docs/benchmarks.md#build-loop)); the tests themselves run
  0.16 s slower ([B7](docs/benchmarks.md#build-loop)).
