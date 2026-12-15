- The receipt format of `docs/receipt.md` now has a library, `reseetz-receipt`: it builds and
  encodes signed receipts and strictly parses and verifies them (signature first, then the
  body and its field rules), and checks a disclosed part against its commitment. The worked
  examples in `docs/receipt-examples/` parse with it and rebuild byte for byte.
