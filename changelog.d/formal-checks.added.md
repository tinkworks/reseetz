- Formal checks, aimed narrowly (docs/verification.md): a TLA+ spec of the job queue's claim,
  rescue and finish protocol, loom model tests for `reseetz loadgen`'s request budget, and a Kani proof
  of the tunnel path's percent-escape decoding. Each runs as a step of an existing CI job only when
  its files change, and in full every night; `scripts/verify.sh` runs them locally.
