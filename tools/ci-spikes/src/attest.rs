//! Attestations: a signer (a developer's pre-push gate, or an always-warm CI machine) signs
//! `(input key, checks run, tool versions, result)`; PR CI verifies the signature against a
//! public key committed to the repository and recomputes the input key from the PR's tree.
//! A green from the statement then means "the holder of that key says these checks passed on
//! exactly these inputs", and no more.

use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};

/// What is signed. Text, one field per line, so a human can read a stored attestation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement {
    pub key_hex: String,
    pub checks: String,
    pub tools_hex: String,
    pub pass: bool,
}

impl Statement {
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        format!(
            "reseetz-attest v1\nkey {}\nchecks {}\ntools {}\nresult {}\n",
            self.key_hex,
            self.checks,
            self.tools_hex,
            if self.pass { "pass" } else { "fail" }
        )
        .into_bytes()
    }
}

/// A new PKCS#8 Ed25519 key.
///
/// # Panics
/// If the system RNG fails.
#[must_use]
pub fn generate() -> Vec<u8> {
    Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).expect("rng").as_ref().to_vec()
}

/// Signs `st` with a PKCS#8 key; returns `(public key, signature)`.
///
/// # Errors
/// If the key doesn't parse.
pub fn sign(pkcs8: &[u8], st: &Statement) -> Result<(Vec<u8>, Vec<u8>), ring::error::KeyRejected> {
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8)?;
    Ok((kp.public_key().as_ref().to_vec(), kp.sign(&st.to_bytes()).as_ref().to_vec()))
}

/// Whether `sig` is a valid signature of `st` by `public`.
#[must_use]
pub fn verify(public: &[u8], st: &Statement, sig: &[u8]) -> bool {
    UnparsedPublicKey::new(&ED25519, public).verify(&st.to_bytes(), sig).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st() -> Statement {
        Statement { key_hex: "ab".repeat(32), checks: "fmt,lint,test".into(), tools_hex: "cd".repeat(32), pass: true }
    }

    #[test]
    fn a_signed_statement_verifies_and_any_changed_field_does_not() {
        let k = generate();
        let (pk, sig) = sign(&k, &st()).unwrap();
        assert!(verify(&pk, &st(), &sig));
        let mut other = st();
        other.key_hex = "00".repeat(32);
        assert!(!verify(&pk, &other, &sig), "another tree");
        let mut fail = st();
        fail.pass = false;
        assert!(!verify(&pk, &fail, &sig), "another result");
        let (other_pk, _) = sign(&generate(), &st()).unwrap();
        assert!(!verify(&other_pk, &st(), &sig), "another signer");
    }
}
