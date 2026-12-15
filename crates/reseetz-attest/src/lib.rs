//! Pre-push attestations (docs/attest.md).
//!
//! The pre-push gate (`scripts/prepush.sh --attest`) runs the checks in a clean worktree of a
//! commit, then signs a [`Statement`]: the commit's tree key, the checks it ran, a hash of the tool
//! pins and the result. PR CI recomputes the key and tools hash from the PR's tree and accepts the
//! [`Attestation`] only if its signer is on the committed allowlist ([`Signers`]), the signature
//! holds, the tree and tools match, the result is a pass and the checks cover the required set
//! ([`verify`]).
//!
//! A green from this means "the holder of an allowlisted key says these checks passed on exactly
//! this tree", and no more: main's CI still runs everything after the merge.

pub mod git;
pub mod key;
pub mod signers;
pub mod statement;

pub use key::{Entry, parse_ls_tree, tools_hash, tree_key};
pub use signers::Signers;
pub use statement::{Attestation, Statement};

use ring::rand::SystemRandom;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use zeroize::Zeroizing;

/// Errors from keys, parsing and git.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a PKCS#8 Ed25519 key")]
    Key,
    #[error("the system random generator failed")]
    Rng,
    #[error("line {line}: {what}")]
    Parse { line: usize, what: String },
    #[error("git {args}: {detail}")]
    Git { args: String, detail: String },
}

/// Why an attestation was rejected. Each variant names the one thing that didn't hold.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Rejection {
    #[error("signer {0} is not on the allowlist")]
    UnknownSigner(String),
    #[error("the signature does not match the statement")]
    BadSignature,
    #[error("signed for another tree (key {signed}, this tree is {actual})")]
    TreeMismatch { signed: String, actual: String },
    #[error("signed with other tool pins (tools {signed}, this tree has {actual})")]
    ToolsMismatch { signed: String, actual: String },
    #[error("the gate reported a failure")]
    Failed,
    #[error("checks not covered: {}", .0.join(","))]
    MissingChecks(Vec<String>),
}

/// An accepted attestation: who signed it and what they ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verified {
    pub signer: String,
    pub checks: Vec<String>,
}

/// A new PKCS#8 Ed25519 private key, wiped from memory when dropped. (ring's own buffer for it is
/// not wiped; that is ring's to fix.)
pub fn generate() -> Result<Zeroizing<Vec<u8>>, Error> {
    Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map(|d| Zeroizing::new(d.as_ref().to_vec())).map_err(|_| Error::Rng)
}

/// The public key (32 bytes) of a PKCS#8 Ed25519 key.
pub fn public_key(pkcs8: &[u8]) -> Result<Vec<u8>, Error> {
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| Error::Key)?;
    Ok(kp.public_key().as_ref().to_vec())
}

/// Signs `statement` with a PKCS#8 Ed25519 key.
pub fn sign(pkcs8: &[u8], statement: Statement) -> Result<Attestation, Error> {
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| Error::Key)?;
    let signature = kp.sign(&statement.to_bytes()).as_ref().to_vec();
    Ok(Attestation { statement, signer: kp.public_key().as_ref().to_vec(), signature })
}

/// Checks `att` against this tree's key and tools hash, the allowlist and the required checks.
/// The signer is checked first, so a key nobody listed gets no further than its name.
pub fn verify(att: &Attestation, key: &[u8; 32], tools: &[u8; 32], signers: &Signers, required: &[String]) -> Result<Verified, Rejection> {
    let Some(name) = signers.name_of(&att.signer) else {
        return Err(Rejection::UnknownSigner(hex(&att.signer)));
    };
    UnparsedPublicKey::new(&ED25519, &att.signer).verify(&att.statement.to_bytes(), &att.signature).map_err(|_| Rejection::BadSignature)?;
    let st = &att.statement;
    if st.key != *key {
        return Err(Rejection::TreeMismatch { signed: hex(&st.key), actual: hex(key) });
    }
    if st.tools != *tools {
        return Err(Rejection::ToolsMismatch { signed: hex(&st.tools), actual: hex(tools) });
    }
    if !st.pass {
        return Err(Rejection::Failed);
    }
    let missing: Vec<String> = required.iter().filter(|r| !st.checks.contains(r)).cloned().collect();
    if !missing.is_empty() {
        return Err(Rejection::MissingChecks(missing));
    }
    Ok(Verified { signer: name.to_owned(), checks: st.checks.clone() })
}

/// Lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Lowercase hex of exactly `N` bytes, or `None`.
pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let raw = s.as_bytes();
    if raw.len() != N.checked_mul(2)? {
        return None;
    }
    let mut out = [0u8; N];
    let (pairs, _) = raw.as_chunks::<2>();
    for (o, pair) in out.iter_mut().zip(pairs) {
        let digit = |c: u8| match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        };
        *o = (digit(pair[0])? << 4) | digit(pair[1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statement() -> Statement {
        Statement { key: [0xab; 32], checks: vec!["fmt".into(), "clippy".into(), "test".into()], tools: [0xcd; 32], pass: true }
    }

    fn setup() -> (zeroize::Zeroizing<Vec<u8>>, Attestation, Signers) {
        let k = generate().expect("must succeed");
        let att = sign(&k, statement()).expect("must succeed");
        let signers = Signers::parse(&format!("{} alice\n", hex(&public_key(&k).expect("must succeed")))).expect("must succeed");
        (k, att, signers)
    }

    fn req(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn an_allowlisted_signature_on_this_tree_verifies() {
        let (_, att, signers) = setup();
        let ok = verify(&att, &[0xab; 32], &[0xcd; 32], &signers, &req(&["fmt", "test"])).expect("must succeed");
        assert_eq!(ok.signer, "alice");
        assert_eq!(ok.checks, req(&["fmt", "clippy", "test"]));
    }

    #[test]
    fn a_tampered_tree_is_rejected() {
        let (_, att, signers) = setup();
        let err = verify(&att, &[0x00; 32], &[0xcd; 32], &signers, &[]).expect_err("must fail");
        assert!(matches!(err, Rejection::TreeMismatch { .. }), "{err}");
        // Rewriting the key in the statement to match breaks the signature instead.
        let mut forged = att.clone();
        forged.statement.key = [0x00; 32];
        assert_eq!(verify(&forged, &[0x00; 32], &[0xcd; 32], &signers, &[]), Err(Rejection::BadSignature));
    }

    #[test]
    fn a_tampered_result_or_check_set_is_rejected() {
        let (_, att, signers) = setup();
        let mut flipped = att.clone();
        flipped.statement.pass = false;
        assert_eq!(verify(&flipped, &[0xab; 32], &[0xcd; 32], &signers, &[]), Err(Rejection::BadSignature));
        let mut more = att.clone();
        more.statement.checks.push("deny".into());
        assert_eq!(verify(&more, &[0xab; 32], &[0xcd; 32], &signers, &req(&["deny"])), Err(Rejection::BadSignature));
    }

    #[test]
    fn a_signed_failure_is_rejected() {
        let k = generate().expect("must succeed");
        let mut st = statement();
        st.pass = false;
        let att = sign(&k, st).expect("must succeed");
        let signers = Signers::parse(&format!("{} bob\n", hex(&public_key(&k).expect("must succeed")))).expect("must succeed");
        assert_eq!(verify(&att, &[0xab; 32], &[0xcd; 32], &signers, &[]), Err(Rejection::Failed));
    }

    #[test]
    fn a_tampered_signer_is_rejected() {
        let (_, att, signers) = setup();
        // Signed by a key nobody listed.
        let stranger = sign(&generate().expect("must succeed"), statement()).expect("must succeed");
        assert!(matches!(verify(&stranger, &[0xab; 32], &[0xcd; 32], &signers, &[]), Err(Rejection::UnknownSigner(_))));
        // A listed signer's name on a stranger's signature.
        let mut swapped = stranger.clone();
        swapped.signer.clone_from(&att.signer);
        assert_eq!(verify(&swapped, &[0xab; 32], &[0xcd; 32], &signers, &[]), Err(Rejection::BadSignature));
    }

    #[test]
    fn other_tool_pins_and_uncovered_checks_are_rejected() {
        let (_, att, signers) = setup();
        assert!(matches!(verify(&att, &[0xab; 32], &[0x00; 32], &signers, &[]), Err(Rejection::ToolsMismatch { .. })));
        assert_eq!(
            verify(&att, &[0xab; 32], &[0xcd; 32], &signers, &req(&["fmt", "deny", "web"])),
            Err(Rejection::MissingChecks(req(&["deny", "web"])))
        );
    }

    #[test]
    fn hex_round_trips_and_rejects_the_wrong_length_or_case() {
        let b = [0x00, 0x7f, 0xff, 0x10];
        assert_eq!(unhex::<4>(&hex(&b)), Some(b));
        assert_eq!(unhex::<4>("007fff1"), None);
        assert_eq!(unhex::<4>("007FFF10"), None);
        assert_eq!(unhex::<4>("007fff10ab"), None);
        assert_eq!(unhex::<2>("zz00"), None);
    }
}
