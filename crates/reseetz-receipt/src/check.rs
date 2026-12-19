//! Check receipts (docs/check-receipt.md): the signed result of one check run on a developer's own
//! machine, so a CI service can reuse it instead of running the check again.
//!
//! A check receipt is its own document, not a version of the exchange receipt: it has its own
//! signing domain ([`CHECK_DOMAIN`]), so a signature over one can never be read as the other. It
//! uses the same restricted CBOR profile and the same order of work as [`Receipt::parse`](crate::Receipt::parse):
//! size, envelope, version, signature, and only then the body and its field rules.
//!
//! It proves only that the holder of `signer` says this check had this outcome on these inputs.
//! Whether that key is trusted, and whether `subject` is the digest the service would compute for
//! the same check, is the verifier's to decide.

use ring::signature::{ED25519, UnparsedPublicKey};

use crate::cbor::{self, Item};
use crate::{Error, SIGNATURE_LEN, SIGNER_LEN, bytes_of, fields, text, uint};

/// Check receipt version 1, the only one.
pub const CHECK_VERSION: u64 = 1;
/// The largest check receipt a parser reads.
pub const MAX_CHECK_RECEIPT_BYTES: usize = 1_024;
/// The longest `repository`, in bytes.
pub const MAX_REPOSITORY_BYTES: usize = 200;
/// The longest `check` name, in bytes.
pub const MAX_CHECK_NAME_BYTES: usize = 64;
/// The length of `subject` and `log`: SHA-256.
pub const DIGEST_LEN: usize = 32;
/// `outcome`: the check passed.
pub const OUTCOME_PASSED: u64 = 1;
/// `outcome`: the check failed.
pub const OUTCOME_FAILED: u64 = 2;
/// The domain that starts every signed check message.
pub const CHECK_DOMAIN: &[u8] = b"reseetz-check\0";

/// What a check receipt says: which check, on which inputs, with which outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckBody {
    /// The repository, `owner/name`, lowercase.
    pub repository: String,
    /// The digest the CI service keys answers by, such as mek's job inputs: the files the check
    /// could see, its arguments and the versions of its tools.
    pub subject: [u8; DIGEST_LEN],
    /// The check's name, for people: `clippy`, `test`. A verifier never decides on it.
    pub check: String,
    /// [`OUTCOME_PASSED`] or [`OUTCOME_FAILED`].
    pub outcome: u64,
    /// When the check started, in nanoseconds since the Unix epoch, by the signer's clock.
    pub started_ns: u64,
    /// How long it ran, in nanoseconds.
    pub elapsed_ns: u64,
    /// SHA-256 of the check's log, so a log sent later can be matched to this receipt.
    pub log: [u8; DIGEST_LEN],
}

impl CheckBody {
    /// Checks the fields against docs/check-receipt.md.
    pub fn validate(&self) -> Result<(), Error> {
        check_repository(&self.repository)?;
        check_name(&self.check)?;
        check_outcome(self.outcome)
    }

    /// The canonical encoding: one map with keys 1 to 7. The fields are validated first.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 7);
        cbor::write_uint(&mut out, 1);
        cbor::write_text(&mut out, &self.repository);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, &self.subject);
        cbor::write_uint(&mut out, 3);
        cbor::write_text(&mut out, &self.check);
        cbor::write_uint(&mut out, 4);
        cbor::write_uint(&mut out, self.outcome);
        cbor::write_uint(&mut out, 5);
        cbor::write_uint(&mut out, self.started_ns);
        cbor::write_uint(&mut out, 6);
        cbor::write_uint(&mut out, self.elapsed_ns);
        cbor::write_uint(&mut out, 7);
        cbor::write_bytes(&mut out, &self.log);
        Ok(out)
    }

    /// Whether the check passed.
    pub fn passed(&self) -> bool {
        self.outcome == OUTCOME_PASSED
    }
}

/// A signed check receipt, with the exact body bytes that were signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckReceipt {
    /// The decoded body.
    pub body: CheckBody,
    /// The signer's Ed25519 public key.
    pub signer: [u8; SIGNER_LEN],
    /// The signature over [`check_signed_message`].
    pub signature: [u8; SIGNATURE_LEN],
    body_bytes: Vec<u8>,
}

impl CheckReceipt {
    /// Builds a receipt for `body`. As with [`Receipt::build`](crate::Receipt::build), the caller
    /// signs `check_signed_message(CHECK_VERSION, body_bytes)` with its own key: this crate never
    /// holds a private key. A body outside the format is refused before anything is signed.
    pub fn build(body: &CheckBody, signer: [u8; SIGNER_LEN], sign: impl FnOnce(&[u8]) -> [u8; SIGNATURE_LEN]) -> Result<Self, Error> {
        let body_bytes = body.encode()?;
        let signature = sign(&check_signed_message(CHECK_VERSION, &body_bytes));
        Ok(CheckReceipt { body: body.clone(), signer, signature, body_bytes })
    }

    /// Parses and verifies a check receipt: size, envelope, version and signature before the body
    /// is decoded, then the body's field rules. Never panics on any input.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_CHECK_RECEIPT_BYTES {
            return Err(Error::CheckTooLarge);
        }
        let envelope = cbor::decode(bytes)?;
        let [version_item, body_item, signer_item, signature_item] = fields(&envelope, "check receipt", &[1, 2, 3, 4])?[..] else {
            return Err(Error::UnexpectedField("check receipt"));
        };
        let version = uint(version_item, "version")?;
        if version != CHECK_VERSION {
            return Err(Error::UnknownVersion(version));
        }
        let Item::Bytes(body_bytes) = body_item else {
            return Err(Error::WrongType("body"));
        };
        let mut signer = [0u8; SIGNER_LEN];
        signer.copy_from_slice(bytes_of(signer_item, "signer", SIGNER_LEN)?);
        let mut signature = [0u8; SIGNATURE_LEN];
        signature.copy_from_slice(bytes_of(signature_item, "signature", SIGNATURE_LEN)?);
        UnparsedPublicKey::new(&ED25519, &signer)
            .verify(&check_signed_message(version, body_bytes), &signature)
            .map_err(|_| Error::BadSignature)?;

        let decoded = cbor::decode(body_bytes)?;
        let [repository, subject, check, outcome, started, elapsed, log] = fields(&decoded, "check body", &[1, 2, 3, 4, 5, 6, 7])?[..]
        else {
            return Err(Error::UnexpectedField("check body"));
        };
        let body = CheckBody {
            repository: text(repository, "repository")?.to_owned(),
            subject: digest(subject, "subject")?,
            check: text(check, "check")?.to_owned(),
            outcome: uint(outcome, "outcome")?,
            started_ns: uint(started, "started_ns")?,
            elapsed_ns: uint(elapsed, "elapsed_ns")?,
            log: digest(log, "log")?,
        };
        body.validate()?;
        Ok(CheckReceipt { body, signer, signature, body_bytes: body_bytes.clone() })
    }

    /// The canonical encoding: for a parsed receipt, the input byte for byte.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 4);
        cbor::write_uint(&mut out, 1);
        cbor::write_uint(&mut out, CHECK_VERSION);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, &self.body_bytes);
        cbor::write_uint(&mut out, 3);
        cbor::write_bytes(&mut out, &self.signer);
        cbor::write_uint(&mut out, 4);
        cbor::write_bytes(&mut out, &self.signature);
        out
    }

    /// The exact body bytes, as signed.
    pub fn body_bytes(&self) -> &[u8] {
        &self.body_bytes
    }
}

/// The message a check receipt's signature covers: `"reseetz-check" 0x00 || cbor(version) || body`.
pub fn check_signed_message(version: u64, body_bytes: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    message.extend(CHECK_DOMAIN);
    cbor::write_uint(&mut message, version);
    message.extend(body_bytes);
    message
}

fn digest(item: &Item, field: &'static str) -> Result<[u8; DIGEST_LEN], Error> {
    let mut out = [0u8; DIGEST_LEN];
    out.copy_from_slice(bytes_of(item, field, DIGEST_LEN)?);
    Ok(out)
}

/// `owner/name`: exactly one `/`, each side 1 or more of `a-z 0-9 . _ -`, at most
/// [`MAX_REPOSITORY_BYTES`] in all. GitHub's names ignore case, so only lowercase is written.
fn check_repository(repository: &str) -> Result<(), Error> {
    let allowed = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-');
    let ok = repository.len() <= MAX_REPOSITORY_BYTES
        && repository
            .split_once('/')
            .is_some_and(|(owner, name)| !owner.is_empty() && !name.is_empty() && owner.bytes().all(allowed) && name.bytes().all(allowed));
    if ok { Ok(()) } else { Err(Error::BadRepository) }
}

/// 1 to [`MAX_CHECK_NAME_BYTES`] printable ASCII bytes, no space.
fn check_name(check: &str) -> Result<(), Error> {
    let ok = (1..=MAX_CHECK_NAME_BYTES).contains(&check.len()) && check.bytes().all(|b| b.is_ascii_graphic());
    if ok { Ok(()) } else { Err(Error::BadCheckName) }
}

fn check_outcome(outcome: u64) -> Result<(), Error> {
    if outcome == OUTCOME_PASSED || outcome == OUTCOME_FAILED { Ok(()) } else { Err(Error::BadOutcome(outcome)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    fn keypair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("32-byte seed")
    }

    fn signer(pair: &Ed25519KeyPair) -> [u8; SIGNER_LEN] {
        pair.public_key().as_ref().try_into().expect("32 bytes")
    }

    fn sign(pair: &Ed25519KeyPair) -> impl FnOnce(&[u8]) -> [u8; SIGNATURE_LEN] + '_ {
        |message| pair.sign(message).as_ref().try_into().expect("64 bytes")
    }

    fn body() -> CheckBody {
        CheckBody {
            repository: "acme/widgets".into(),
            subject: [7; DIGEST_LEN],
            check: "clippy".into(),
            outcome: OUTCOME_PASSED,
            started_ns: 1_766_000_000_000_000_000,
            elapsed_ns: 12_000_000_000,
            log: [9; DIGEST_LEN],
        }
    }

    fn built(body: &CheckBody) -> CheckReceipt {
        let pair = keypair(1);
        CheckReceipt::build(body, signer(&pair), sign(&pair)).expect("a valid body builds")
    }

    /// The envelope around `body_bytes`, signed by seed 1 whatever the body says.
    fn signed_raw(version: u64, body_bytes: &[u8]) -> Vec<u8> {
        let pair = keypair(1);
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 4);
        cbor::write_uint(&mut out, 1);
        cbor::write_uint(&mut out, version);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, body_bytes);
        cbor::write_uint(&mut out, 3);
        cbor::write_bytes(&mut out, &signer(&pair));
        cbor::write_uint(&mut out, 4);
        cbor::write_bytes(&mut out, pair.sign(&check_signed_message(version, body_bytes)).as_ref());
        out
    }

    #[test]
    fn a_check_receipt_round_trips_byte_for_byte() {
        let receipt = built(&body());
        let bytes = receipt.encode();
        let parsed = CheckReceipt::parse(&bytes).expect("parses");
        assert_eq!(parsed, receipt);
        assert_eq!(parsed.encode(), bytes);
        assert!(parsed.body.passed());
        assert!(bytes.len() < 300, "a check receipt is small: {} bytes", bytes.len());
    }

    #[test]
    fn every_changed_byte_fails() {
        let bytes = built(&body()).encode();
        for at in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[at] ^= 1;
            assert!(CheckReceipt::parse(&changed).is_err(), "byte {at} changed and the receipt still verified");
        }
    }

    #[test]
    fn an_exchange_receipt_signature_is_not_a_check_signature() {
        // The same body bytes signed in the exchange receipt's domain must not verify here.
        let pair = keypair(1);
        let body_bytes = body().encode().expect("encodes");
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 4);
        cbor::write_uint(&mut out, 1);
        cbor::write_uint(&mut out, CHECK_VERSION);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, &body_bytes);
        cbor::write_uint(&mut out, 3);
        cbor::write_bytes(&mut out, &signer(&pair));
        cbor::write_uint(&mut out, 4);
        cbor::write_bytes(&mut out, pair.sign(&crate::signed_message(CHECK_VERSION, &body_bytes)).as_ref());
        assert_eq!(CheckReceipt::parse(&out), Err(Error::BadSignature));
    }

    #[test]
    fn a_check_receipt_is_not_an_exchange_receipt() {
        assert!(crate::Receipt::parse(&built(&body()).encode()).is_err());
    }

    #[test]
    fn unknown_versions_are_refused_before_the_signature() {
        let body_bytes = body().encode().expect("encodes");
        for version in [0, 2, u64::MAX] {
            assert_eq!(CheckReceipt::parse(&signed_raw(version, &body_bytes)), Err(Error::UnknownVersion(version)));
        }
    }

    /// A name, a change that breaks a body, and the error both sides must give.
    type Case = (&'static str, fn(&mut CheckBody), fn() -> Error);

    #[test]
    fn the_writer_refuses_what_the_reader_refuses() {
        let cases: Vec<Case> = vec![
            ("uppercase repository", |b| b.repository = "Acme/widgets".into(), || Error::BadRepository),
            ("no slash", |b| b.repository = "widgets".into(), || Error::BadRepository),
            ("two slashes", |b| b.repository = "a/b/c".into(), || Error::BadRepository),
            ("empty owner", |b| b.repository = "/widgets".into(), || Error::BadRepository),
            ("long repository", |b| b.repository = format!("a/{}", "b".repeat(MAX_REPOSITORY_BYTES)), || Error::BadRepository),
            ("empty check", |b| b.check = String::new(), || Error::BadCheckName),
            ("check with a space", |b| b.check = "cargo test".into(), || Error::BadCheckName),
            ("outcome 0", |b| b.outcome = 0, || Error::BadOutcome(0)),
            ("outcome 3", |b| b.outcome = 3, || Error::BadOutcome(3)),
        ];
        for (name, change, error) in cases {
            let mut bad = body();
            change(&mut bad);
            let pair = keypair(1);
            assert_eq!(CheckReceipt::build(&bad, signer(&pair), sign(&pair)), Err(error()), "{name}: the writer");
            let raw = unchecked_body(&bad);
            assert_eq!(CheckReceipt::parse(&signed_raw(CHECK_VERSION, &raw)), Err(error()), "{name}: the reader");
        }
    }

    #[test]
    fn a_body_with_a_missing_or_extra_field_is_refused() {
        let mut short = Vec::new();
        cbor::write_head(&mut short, cbor::MAP_BASE, 1);
        cbor::write_uint(&mut short, 1);
        cbor::write_text(&mut short, "a/b");
        assert_eq!(CheckReceipt::parse(&signed_raw(CHECK_VERSION, &short)), Err(Error::UnexpectedField("check body")));
        let mut long = unchecked_body(&body());
        long[0] = cbor::MAP_BASE | 8;
        long.extend([8, 0]);
        assert_eq!(CheckReceipt::parse(&signed_raw(CHECK_VERSION, &long)), Err(Error::UnexpectedField("check body")));
    }

    #[test]
    fn oversized_input_is_refused_before_decoding() {
        assert_eq!(CheckReceipt::parse(&vec![0; MAX_CHECK_RECEIPT_BYTES + 1]), Err(Error::CheckTooLarge));
    }

    /// The body's encoding without the writer's checks.
    fn unchecked_body(b: &CheckBody) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 7);
        cbor::write_uint(&mut out, 1);
        cbor::write_text(&mut out, &b.repository);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, &b.subject);
        cbor::write_uint(&mut out, 3);
        cbor::write_text(&mut out, &b.check);
        cbor::write_uint(&mut out, 4);
        cbor::write_uint(&mut out, b.outcome);
        cbor::write_uint(&mut out, 5);
        cbor::write_uint(&mut out, b.started_ns);
        cbor::write_uint(&mut out, 6);
        cbor::write_uint(&mut out, b.elapsed_ns);
        cbor::write_uint(&mut out, 7);
        cbor::write_bytes(&mut out, &b.log);
        out
    }

    /// Property tests (tear-pbt). A failure prints a `PBT_REPLAY=tpbt2_...` line that replays it.
    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        fn digest32() -> Gen<[u8; DIGEST_LEN]> {
            gens::bytes().min_len(DIGEST_LEN).max_len(DIGEST_LEN).map(|v: Vec<u8>| v.try_into().unwrap_or([0u8; DIGEST_LEN]))
        }

        fn word(alphabet: &'static [u8], max: usize) -> Gen<String> {
            let top = u8::try_from(alphabet.len().saturating_sub(1)).unwrap_or(0);
            gens::vec(gens::u8_range(0..=top), 0..=max)
                .map(move |idx| idx.iter().map(|i| char::from(alphabet.get(usize::from(*i)).copied().unwrap_or(b'a'))).collect())
        }

        #[test]
        fn a_valid_body_round_trips_and_an_invalid_one_is_refused_by_both_sides() {
            let bodies = gens::tuple((
                word(b"ab9._-/A ", 24),
                digest32(),
                word(b"cl-py_T :", 12),
                gens::u64_range(0..=3),
                gens::u64_range(0..=u64::MAX),
                gens::u64_range(0..=u64::MAX),
                digest32(),
            ));
            property(bodies, |_cx, (repository, subject, check, outcome, started_ns, elapsed_ns, log)| {
                let body = CheckBody { repository, subject, check, outcome, started_ns, elapsed_ns, log };
                let pair = keypair(2);
                match CheckReceipt::build(&body, signer(&pair), sign(&pair)) {
                    Ok(receipt) => prop_assert_eq!(CheckReceipt::parse(&receipt.encode()), Ok(receipt)),
                    Err(error) => prop_assert_eq!(CheckReceipt::parse(&signed_raw(CHECK_VERSION, &unchecked_body(&body))), Err(error)),
                }
            })
            .check();
        }

        #[test]
        fn arbitrary_bytes_never_panic_the_check_parser() {
            property(gens::bytes().min_len(0).max_len(MAX_CHECK_RECEIPT_BYTES), |_cx, bytes: Vec<u8>| {
                if let Ok(receipt) = CheckReceipt::parse(&bytes) {
                    prop_assert_eq!(receipt.encode(), bytes);
                }
            })
            .check();
        }
    }
}
