- `reseetz_receipt::NotaryIdentity` names the notary a provider proof comes from: its host and Ed25519
  public key, in one canonical encoding, strictly parsed. A verifier accepts only notaries on its own
  allowlist (docs/receipt.md, "The notary's identity").
