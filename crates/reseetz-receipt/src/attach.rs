//! Receipt attachments (docs/attachment.md): a signed statement that these receipts support
//! this change, bound to the exact commit.
//!
//! An exchange receipt is signed at capture, before any commit exists, so it cannot name one. An
//! attachment is a second, small signed document that does: it holds the repository, the commit's
//! object id and the SHA-256 of each receipt it covers, and nothing of what a receipt holds. It
//! is safe to publish; the receipts are not and travel separately.
//!
//! Its own signing domain ([`ATTACH_DOMAIN`]) keeps its signature from being read as a receipt's
//! or a check receipt's. [`verify`] never panics, bounds every input, and fails closed: no
//! attachment, two attachments, another repository, another commit, or a receipt set that is not
//! exactly the one signed are all errors.
//!
//! It proves only that the holder of an allowed `signer` says these receipts support this commit. Whether
//! that key counts, and what the receipts' own signers prove, is the caller's to decide.

use crate::cbor::{self, Item};
use crate::check::{DIGEST_LEN, check_repository};
use crate::{Error, MAX_RECEIPT_BYTES, Receipt, SIGNATURE_LEN, SIGNER_LEN, bytes_of, fields, text, uint};

/// Attachment version 1, the only one.
pub const ATTACH_VERSION: u64 = 1;
/// The domain that starts every signed attachment message.
pub const ATTACH_DOMAIN: &[u8] = b"reseetz-attach\0";
/// The largest attachment a parser reads.
pub const MAX_ATTACHMENT_BYTES: usize = 1_024;
/// The most receipts one attachment covers.
pub const MAX_ATTACHED_RECEIPTS: usize = 16;
/// A SHA-1 git object id.
pub const COMMIT_SHA1_LEN: usize = 20;
/// A SHA-256 git object id.
pub const COMMIT_SHA256_LEN: usize = 32;

/// What an attachment says: this repository's commit is supported by these receipts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachBody {
    /// The repository, `owner/name`, lowercase (the rule of check receipts).
    pub repository: String,
    /// The commit's git object id: 20 bytes (SHA-1) or 32 (SHA-256). Never abbreviated.
    pub commit: Vec<u8>,
    /// SHA-256 of each covered receipt's canonical encoding, strictly ascending, 1 to
    /// [`MAX_ATTACHED_RECEIPTS`] of them.
    pub receipts: Vec<[u8; DIGEST_LEN]>,
}

impl AttachBody {
    /// A body covering `receipts`, their digests sorted. A repeated receipt is refused by
    /// [`validate`](Self::validate), not merged.
    pub fn for_receipts(repository: &str, commit: &[u8], receipts: &[&Receipt]) -> Self {
        let mut digests: Vec<_> = receipts.iter().map(|r| r.chain_hash()).collect();
        digests.sort_unstable();
        AttachBody { repository: repository.to_owned(), commit: commit.to_vec(), receipts: digests }
    }

    /// Checks the fields against docs/attachment.md.
    pub fn validate(&self) -> Result<(), Error> {
        check_repository(&self.repository)?;
        if self.commit.len() != COMMIT_SHA1_LEN && self.commit.len() != COMMIT_SHA256_LEN {
            return Err(Error::BadCommitId);
        }
        if self.receipts.is_empty() || self.receipts.len() > MAX_ATTACHED_RECEIPTS || !self.receipts.windows(2).all(|w| w[0] < w[1]) {
            return Err(Error::BadReceiptDigests);
        }
        Ok(())
    }

    /// The canonical encoding: one map with keys 1 to 3. The fields are validated first.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 3);
        cbor::write_uint(&mut out, 1);
        cbor::write_text(&mut out, &self.repository);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, &self.commit);
        cbor::write_uint(&mut out, 3);
        cbor::write_head(&mut out, cbor::ARRAY_BASE, cbor::len64(self.receipts.len()));
        for receipt in &self.receipts {
            cbor::write_bytes(&mut out, receipt);
        }
        Ok(out)
    }
}

/// A signed attachment, with the exact body bytes that were signed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// The decoded body.
    pub body: AttachBody,
    /// The signer's Ed25519 public key.
    pub signer: [u8; SIGNER_LEN],
    /// The signature over [`attach_signed_message`].
    pub signature: [u8; SIGNATURE_LEN],
    body_bytes: Vec<u8>,
}

impl Attachment {
    /// Builds an attachment for `body`. As with [`Receipt::build`], the caller signs
    /// `attach_signed_message(ATTACH_VERSION, body_bytes)` with its own key. A body outside the
    /// format is refused before anything is signed.
    pub fn build(body: &AttachBody, signer: [u8; SIGNER_LEN], sign: impl FnOnce(&[u8]) -> [u8; SIGNATURE_LEN]) -> Result<Self, Error> {
        let body_bytes = body.encode()?;
        let signature = sign(&attach_signed_message(ATTACH_VERSION, &body_bytes));
        Ok(Attachment { body: body.clone(), signer, signature, body_bytes })
    }

    /// Parses and verifies an attachment: size, envelope, version and signature before the body
    /// is decoded, then the body's field rules. Never panics on any input.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(Error::AttachmentTooLarge);
        }
        let envelope = cbor::decode(bytes)?;
        let [version_item, body_item, signer_item, signature_item] = fields(&envelope, "attachment", &[1, 2, 3, 4])?[..] else {
            return Err(Error::UnexpectedField("attachment"));
        };
        let version = uint(version_item, "version")?;
        if version != ATTACH_VERSION {
            return Err(Error::UnknownVersion(version));
        }
        let Item::Bytes(body_bytes) = body_item else {
            return Err(Error::WrongType("body"));
        };
        let mut signer = [0u8; SIGNER_LEN];
        signer.copy_from_slice(bytes_of(signer_item, "signer", SIGNER_LEN)?);
        let mut signature = [0u8; SIGNATURE_LEN];
        signature.copy_from_slice(bytes_of(signature_item, "signature", SIGNATURE_LEN)?);
        crate::verify_signature(&signer, &attach_signed_message(version, body_bytes), &signature)?;

        let decoded = cbor::decode(body_bytes)?;
        let [repository, commit, receipts] = fields(&decoded, "attachment body", &[1, 2, 3])?[..] else {
            return Err(Error::UnexpectedField("attachment body"));
        };
        let Item::Bytes(commit) = commit else {
            return Err(Error::WrongType("commit"));
        };
        let Item::Array(items) = receipts else {
            return Err(Error::WrongType("receipts"));
        };
        if items.len() > MAX_ATTACHED_RECEIPTS {
            return Err(Error::BadReceiptDigests);
        }
        let mut digests = Vec::with_capacity(items.len());
        for item in items {
            let mut one = [0u8; DIGEST_LEN];
            one.copy_from_slice(bytes_of(item, "receipt digest", DIGEST_LEN)?);
            digests.push(one);
        }
        let body = AttachBody { repository: text(repository, "repository")?.to_owned(), commit: commit.clone(), receipts: digests };
        body.validate()?;
        Ok(Attachment { body, signer, signature, body_bytes: body_bytes.clone() })
    }

    /// The canonical encoding: for a parsed attachment, the input byte for byte.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 4);
        cbor::write_uint(&mut out, 1);
        cbor::write_uint(&mut out, ATTACH_VERSION);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, &self.body_bytes);
        cbor::write_uint(&mut out, 3);
        cbor::write_bytes(&mut out, &self.signer);
        cbor::write_uint(&mut out, 4);
        cbor::write_bytes(&mut out, &self.signature);
        out
    }
}

/// The message an attachment's signature covers: `"reseetz-attach" 0x00 || cbor(version) || body`.
pub fn attach_signed_message(version: u64, body_bytes: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    message.extend(ATTACH_DOMAIN);
    cbor::write_uint(&mut message, version);
    message.extend(body_bytes);
    message
}

/// What a passed [`verify`] established.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    /// The key that says these receipts support the commit.
    pub attacher: [u8; SIGNER_LEN],
    /// The parsed receipts, in the attachment's digest order.
    pub receipts: Vec<Receipt>,
}

/// Verifies that exactly one attachment among `attachments` binds exactly `receipts` to
/// `commit` of `repository`. `commit` is the full object id of the commit being judged, from the
/// caller's own copy of the repository, never from the attachment.
///
/// Fails when there is no attachment or more than one, when it or a receipt does not parse and
/// verify, when its signer is not in `allowed_attachers` (an empty list allows none; which keys
/// belong in it is the caller's policy, #113), when it names another repository or commit, or when `receipts` is not exactly the set
/// it signed (one missing, one extra, one repeated). Inputs over their size limits are refused
/// before any is decoded.
pub fn verify(
    attachments: &[&[u8]],
    receipts: &[&[u8]],
    repository: &str,
    commit: &[u8],
    allowed_attachers: &[[u8; SIGNER_LEN]],
) -> Result<Verified, Error> {
    let attachment = match attachments {
        [] => return Err(Error::NoAttachment),
        [one] => Attachment::parse(one)?,
        _ => return Err(Error::AmbiguousAttachment),
    };
    if !allowed_attachers.contains(&attachment.signer) {
        return Err(Error::AttacherNotAllowed);
    }
    if attachment.body.repository != repository {
        return Err(Error::AttachedToOtherRepository);
    }
    if attachment.body.commit != commit {
        return Err(Error::AttachedToOtherCommit);
    }
    if receipts.len() != attachment.body.receipts.len() {
        return Err(Error::ReceiptSetMismatch);
    }
    if receipts.iter().any(|r| r.len() > MAX_RECEIPT_BYTES) {
        return Err(Error::TooLarge);
    }
    let mut parsed = Vec::with_capacity(receipts.len());
    for bytes in receipts {
        parsed.push(Receipt::parse(bytes)?);
    }
    parsed.sort_unstable_by_key(Receipt::chain_hash);
    // Both lists are sorted and the signed one has no repeats, so equality is set equality.
    if !parsed.iter().map(Receipt::chain_hash).eq(attachment.body.receipts.iter().copied()) {
        return Err(Error::ReceiptSetMismatch);
    }
    Ok(Verified { attacher: attachment.signer, receipts: parsed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Body, COMMITMENT_LEN, Capture, PART_KIND_REQUEST_BODY, PART_KIND_RESPONSE_BODY, Part};
    use ring::signature::{Ed25519KeyPair, KeyPair};

    const REPO: &str = "acme/widgets";

    fn keypair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("32-byte seed")
    }

    fn signer(pair: &Ed25519KeyPair) -> [u8; SIGNER_LEN] {
        pair.public_key().as_ref().try_into().expect("32 bytes")
    }

    fn sign(pair: &Ed25519KeyPair) -> impl FnOnce(&[u8]) -> [u8; SIGNATURE_LEN] + '_ {
        |message| pair.sign(message).as_ref().try_into().expect("64 bytes")
    }

    /// A receipt that differs from every other `n`.
    fn receipt(n: u8) -> Receipt {
        let body = Body {
            capture: Capture { method: "POST".into(), path: "/v1/messages".into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 },
            split: 0,
            parts: vec![
                Part { kind: PART_KIND_REQUEST_BODY, commitment: [n; COMMITMENT_LEN] },
                Part { kind: PART_KIND_RESPONSE_BODY, commitment: [n; COMMITMENT_LEN] },
            ],
            chain: None,
        };
        let pair = keypair(9);
        Receipt::build(&body, signer(&pair), sign(&pair)).expect("builds")
    }

    fn commit(n: u8) -> Vec<u8> {
        vec![n; COMMIT_SHA1_LEN]
    }

    fn attach(commit: &[u8], receipts: &[&Receipt]) -> Vec<u8> {
        let pair = keypair(1);
        let body = AttachBody::for_receipts(REPO, commit, receipts);
        Attachment::build(&body, signer(&pair), sign(&pair)).expect("builds").encode()
    }

    fn check(attachments: &[&[u8]], receipts: &[&Receipt], commit: &[u8]) -> Result<Verified, Error> {
        let encoded: Vec<Vec<u8>> = receipts.iter().map(|r| r.encode()).collect();
        let refs: Vec<&[u8]> = encoded.iter().map(Vec::as_slice).collect();
        verify(attachments, &refs, REPO, commit, &[signer(&keypair(1))])
    }

    #[test]
    fn an_attached_receipt_verifies_for_its_commit() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        let verified = check(&[&a], &[&r], &commit(1)).expect("verifies");
        assert_eq!(verified.attacher, signer(&keypair(1)));
        assert_eq!(verified.receipts, vec![r]);
        assert!(a.len() < 200, "an attachment is small: {} bytes", a.len());
    }

    #[test]
    fn it_round_trips_byte_for_byte_and_a_sha256_commit_is_accepted() {
        let r = receipt(1);
        let a = attach(&[7; COMMIT_SHA256_LEN], &[&r]);
        assert_eq!(Attachment::parse(&a).expect("parses").encode(), a);
        assert!(check(&[&a], &[&r], &[7; COMMIT_SHA256_LEN]).is_ok());
    }

    #[test]
    fn a_receipt_copied_to_another_commit_does_not_verify() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        assert_eq!(check(&[&a], &[&r], &commit(2)), Err(Error::AttachedToOtherCommit));
        // A commit id that is only a prefix of the signed one is another commit too.
        assert_eq!(check(&[&a], &[&r], &commit(1)[..10]), Err(Error::AttachedToOtherCommit));
    }

    #[test]
    fn a_receipt_copied_to_another_repository_does_not_verify() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        assert_eq!(
            verify(&[&a], &[&r.encode()], "acme/gadgets", &commit(1), &[signer(&keypair(1))]),
            Err(Error::AttachedToOtherRepository)
        );
    }

    #[test]
    fn a_rebase_or_a_squash_merge_makes_a_new_commit_and_the_old_attachment_does_not_follow() {
        // Both rewrite history: the commit that results has another object id. The attachment
        // for the old id says nothing about it, so the new commit has none until one is made.
        let r = receipt(1);
        let before = attach(&commit(1), &[&r]);
        let rebased = commit(2);
        let squashed = commit(3);
        assert_eq!(check(&[&before], &[&r], &rebased), Err(Error::AttachedToOtherCommit));
        assert_eq!(check(&[&before], &[&r], &squashed), Err(Error::AttachedToOtherCommit));
        assert_eq!(check(&[], &[&r], &rebased), Err(Error::NoAttachment));
        let after = attach(&rebased, &[&r]);
        assert!(check(&[&after], &[&r], &rebased).is_ok());
        assert_eq!(check(&[&after], &[&r], &commit(1)), Err(Error::AttachedToOtherCommit));
    }

    #[test]
    fn a_changed_byte_in_the_attachment_fails() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        for at in 0..a.len() {
            let mut changed = a.clone();
            changed[at] ^= 1;
            assert!(check(&[&changed], &[&r], &commit(1)).is_err(), "byte {at} changed and the attachment still verified");
        }
    }

    #[test]
    fn a_changed_byte_in_the_receipt_fails() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        let bytes = r.encode();
        for at in 0..bytes.len() {
            let mut changed = bytes.clone();
            changed[at] ^= 1;
            assert!(
                verify(&[&a], &[&changed], REPO, &commit(1), &[signer(&keypair(1))]).is_err(),
                "byte {at} changed and the receipt still verified"
            );
        }
    }

    #[test]
    fn another_receipt_in_place_of_the_attached_one_fails() {
        let a = attach(&commit(1), &[&receipt(1)]);
        assert_eq!(check(&[&a], &[&receipt(2)], &commit(1)), Err(Error::ReceiptSetMismatch));
    }

    #[test]
    fn a_missing_attachment_or_receipt_fails() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        assert_eq!(check(&[], &[&r], &commit(1)), Err(Error::NoAttachment));
        assert_eq!(check(&[&a], &[], &commit(1)), Err(Error::ReceiptSetMismatch));
    }

    #[test]
    fn two_attachments_for_one_commit_fail_whatever_they_say() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        assert_eq!(check(&[&a, &a], &[&r], &commit(1)), Err(Error::AmbiguousAttachment));
        let other = attach(&commit(1), &[&receipt(2)]);
        assert_eq!(check(&[&a, &other], &[&r], &commit(1)), Err(Error::AmbiguousAttachment));
    }

    #[test]
    fn two_receipts_verify_only_as_exactly_the_signed_pair_in_any_order() {
        let (one, two, three) = (receipt(1), receipt(2), receipt(3));
        let a = attach(&commit(1), &[&one, &two]);
        assert!(check(&[&a], &[&one, &two], &commit(1)).is_ok());
        assert!(check(&[&a], &[&two, &one], &commit(1)).is_ok());
        assert_eq!(check(&[&a], &[&one], &commit(1)), Err(Error::ReceiptSetMismatch));
        assert_eq!(check(&[&a], &[&one, &two, &three], &commit(1)), Err(Error::ReceiptSetMismatch));
        assert_eq!(check(&[&a], &[&one, &three], &commit(1)), Err(Error::ReceiptSetMismatch));
        // The same receipt twice does not stand in for the pair.
        assert_eq!(check(&[&a], &[&one, &one], &commit(1)), Err(Error::ReceiptSetMismatch));
    }

    #[test]
    fn an_attacher_the_caller_does_not_allow_fails() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        let bytes = r.encode();
        let other = signer(&keypair(2));
        assert_eq!(verify(&[&a], &[&bytes], REPO, &commit(1), &[other]), Err(Error::AttacherNotAllowed));
        assert_eq!(verify(&[&a], &[&bytes], REPO, &commit(1), &[]), Err(Error::AttacherNotAllowed));
        assert!(verify(&[&a], &[&bytes], REPO, &commit(1), &[other, signer(&keypair(1))]).is_ok());
    }

    #[test]
    fn a_low_order_key_signs_nothing_even_when_the_caller_allows_it() {
        // Public key 01 00..00 with R = 01 00..00 and S = 0 verifies for any message.
        let mut key = [0u8; SIGNER_LEN];
        key[0] = 1;
        let mut signature = [0u8; SIGNATURE_LEN];
        signature[0] = 1;
        let r = receipt(1);
        let body = AttachBody::for_receipts(REPO, &commit(1), &[&r]);
        let forged = Attachment::build(&body, key, |_| signature).expect("builds").encode();
        assert_eq!(Attachment::parse(&forged), Err(Error::LowOrderSigner));
        assert_eq!(verify(&[&forged], &[&r.encode()], REPO, &commit(1), &[key]), Err(Error::LowOrderSigner));
    }

    #[test]
    fn every_low_order_encoding_is_refused_as_a_signer() {
        assert_eq!(crate::LOW_ORDER_KEYS.len(), 14);
        for hex in crate::LOW_ORDER_KEYS {
            let key: Vec<u8> = (0..32).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).expect("hex")).collect();
            let key: [u8; SIGNER_LEN] = key.try_into().expect("32 bytes");
            assert_eq!(crate::verify_signature(&key, b"anything", &[0; SIGNATURE_LEN]), Err(Error::LowOrderSigner), "{hex}");
        }
        assert_eq!(crate::verify_signature(&signer(&keypair(1)), b"anything", &[0; SIGNATURE_LEN]), Err(Error::BadSignature));
    }

    /// A name, a body the format refuses, and the error both sides must give.
    type Case = (&'static str, AttachBody, fn() -> Error);

    #[test]
    fn the_writer_and_the_reader_refuse_the_same_bodies() {
        let r = receipt(1);
        let good = AttachBody::for_receipts(REPO, &commit(1), &[&r]);
        let digest = r.chain_hash();
        let mut cases: Vec<Case> = Vec::new();
        cases.push(("uppercase repository", AttachBody { repository: "Acme/widgets".into(), ..good.clone() }, || Error::BadRepository));
        cases.push(("19-byte commit", AttachBody { commit: vec![1; 19], ..good.clone() }, || Error::BadCommitId));
        cases.push(("empty commit", AttachBody { commit: vec![], ..good.clone() }, || Error::BadCommitId));
        cases.push(("no receipts", AttachBody { receipts: vec![], ..good.clone() }, || Error::BadReceiptDigests));
        cases.push(("repeated receipt", AttachBody { receipts: vec![digest, digest], ..good.clone() }, || Error::BadReceiptDigests));
        cases.push(("descending", AttachBody { receipts: vec![[2; DIGEST_LEN], [1; DIGEST_LEN]], ..good.clone() }, || {
            Error::BadReceiptDigests
        }));
        let many = (0..=MAX_ATTACHED_RECEIPTS).map(|n| [u8::try_from(n).unwrap_or(0); DIGEST_LEN]).collect();
        cases.push(("too many receipts", AttachBody { receipts: many, ..good }, || Error::BadReceiptDigests));
        let pair = keypair(1);
        for (name, body, error) in cases {
            assert_eq!(Attachment::build(&body, signer(&pair), sign(&pair)), Err(error()), "{name}: the writer");
            let raw = unchecked_body(&body);
            assert_eq!(Attachment::parse(&signed_raw(ATTACH_VERSION, &raw)), Err(error()), "{name}: the reader");
        }
    }

    #[test]
    fn a_signature_from_another_domain_is_not_an_attachment_signature() {
        let r = receipt(1);
        let body = AttachBody::for_receipts(REPO, &commit(1), &[&r]).encode().expect("encodes");
        let pair = keypair(1);
        let mut out = Vec::new();
        envelope(&mut out, ATTACH_VERSION, &body, pair.sign(&crate::check::check_signed_message(ATTACH_VERSION, &body)).as_ref());
        assert_eq!(Attachment::parse(&out), Err(Error::BadSignature));
        // And an attachment is neither a receipt nor a check receipt.
        let a = attach(&commit(1), &[&r]);
        assert!(Receipt::parse(&a).is_err());
        assert!(crate::check::CheckReceipt::parse(&a).is_err());
        assert!(Attachment::parse(&r.encode()).is_err());
    }

    #[test]
    fn unknown_versions_and_oversized_input_are_refused_first() {
        let body = AttachBody::for_receipts(REPO, &commit(1), &[&receipt(1)]).encode().expect("encodes");
        for version in [0, 2, u64::MAX] {
            assert_eq!(Attachment::parse(&signed_raw(version, &body)), Err(Error::UnknownVersion(version)));
        }
        assert_eq!(Attachment::parse(&vec![0; MAX_ATTACHMENT_BYTES + 1]), Err(Error::AttachmentTooLarge));
        let big = vec![0u8; MAX_RECEIPT_BYTES + 1];
        let a = attach(&commit(1), &[&receipt(1)]);
        assert_eq!(verify(&[&a], &[&big], REPO, &commit(1), &[signer(&keypair(1))]), Err(Error::TooLarge));
    }

    #[test]
    fn a_receipt_over_the_attachment_count_limit_is_refused_without_parsing_receipts() {
        let r = receipt(1);
        let a = attach(&commit(1), &[&r]);
        let bytes = r.encode();
        let many: Vec<&[u8]> = (0..1000).map(|_| bytes.as_slice()).collect();
        assert_eq!(verify(&[&a], &many, REPO, &commit(1), &[signer(&keypair(1))]), Err(Error::ReceiptSetMismatch));
    }

    fn envelope(out: &mut Vec<u8>, version: u64, body: &[u8], signature: &[u8]) {
        cbor::write_head(out, cbor::MAP_BASE, 4);
        cbor::write_uint(out, 1);
        cbor::write_uint(out, version);
        cbor::write_uint(out, 2);
        cbor::write_bytes(out, body);
        cbor::write_uint(out, 3);
        cbor::write_bytes(out, &signer(&keypair(1)));
        cbor::write_uint(out, 4);
        cbor::write_bytes(out, signature);
    }

    /// The envelope around `body`, signed by seed 1 whatever the body says.
    fn signed_raw(version: u64, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        envelope(&mut out, version, body, keypair(1).sign(&attach_signed_message(version, body)).as_ref());
        out
    }

    /// The body's encoding without the writer's checks.
    fn unchecked_body(b: &AttachBody) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 3);
        cbor::write_uint(&mut out, 1);
        cbor::write_text(&mut out, &b.repository);
        cbor::write_uint(&mut out, 2);
        cbor::write_bytes(&mut out, &b.commit);
        cbor::write_uint(&mut out, 3);
        cbor::write_head(&mut out, cbor::ARRAY_BASE, cbor::len64(b.receipts.len()));
        for r in &b.receipts {
            cbor::write_bytes(&mut out, r);
        }
        out
    }

    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        #[test]
        fn arbitrary_bytes_never_panic_the_attachment_parser_or_verifier() {
            property(gens::bytes().min_len(0).max_len(MAX_ATTACHMENT_BYTES + 8), |_cx, bytes: Vec<u8>| {
                if let Ok(a) = Attachment::parse(&bytes) {
                    prop_assert_eq!(a.encode(), bytes.clone());
                }
                let _ = verify(&[&bytes], &[&bytes], REPO, &commit(1), &[signer(&keypair(1))]);
            })
            .check();
        }
    }
}
