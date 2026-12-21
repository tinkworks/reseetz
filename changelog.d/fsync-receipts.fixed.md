- Receipts survive a crash or power cut: each receipt and its salts file are fsynced, and the
  receipt directory after them, before the receipt counts as written. A restarted proxy skips a
  newest receipt that does not verify (empty or cut short by a crash), logs its sequence and
  chains from the last one that does, so the lost receipt shows as a missing sequence instead of
  the chain linking to bytes nobody signed. Signing now adds about 6.4 ms per exchange on an
  Apple M3 Max (docs/benchmarks.md, B3).
