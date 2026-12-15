- `reseetz verify <receipt>` checks a version 1 receipt offline (signature, version, structure
  and every field rule), exits 0 on a good receipt and non-zero with the reason on a bad one,
  and reports what was checked and what was not (signer trust, a provider proof, disclosed parts
  and time plausibility). `--require-provider-proof` fails on v1 receipts, which carry no
  provider proof.
