# ci-spikes

Throwaway prototypes and the measurement harness behind
the template's "PR CI in one second" research note (deleted from this repository). Not part of the
template: its own cargo workspace (so the root `Cargo.lock`, `deny.toml` and CI are untouched),
not built or tested by CI, and safe to delete once the tools it explores are built or rejected.

- `src/key.rs`, `src/bin/ci-key.rs`: a job's input key from `git ls-tree` blob ids.
- `src/attest.rs`, `src/bin/attest.rs`: Ed25519 attestations of `(key, checks, tools, result)`.
- `src/cache.rs`: a verdict store with the rules a sound result cache needs, and a tear model test.
- `scripts/`: CI history fetch and stage breakdown (`fetch-ci.sh`, `stages.py`, `wall.py`,
  `logsplit.py`), local cold/warm benchmarks (`local-bench.sh`, `timed-cc`, `hf.py`),
  one-target timings in a 4-vCPU VM (`one-target-bench.sh`), and the
  run-time read trace and impact replay (`trace-reads.sh`, `rtreads.py`, `impact.py`,
  `impact-sum.py`).

```bash
cd tools/ci-spikes && cargo test && cargo build --release
```
