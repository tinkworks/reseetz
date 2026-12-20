//! Receipt format versions 1, 2 and 3: build, encode and strictly parse signed receipts.
//!
//! This crate implements `docs/receipt.md`, the contract: a receipt is one CBOR data item in a
//! restricted profile (see the `cbor` module), the signature is checked before the body it
//! covers is decoded, and every field rule of the spec is a rejection, never a warning.
//! [`commitment`] and the disclosure check implement the per-part commitments that let a part's
//! content stay hidden behind its hash.
//!
//! Building takes a caller-supplied Ed25519 signer (see [`Receipt::build`]): key custody stays
//! with the caller — the proxy's key file, a test seed, a future key store — and this crate
//! never parses a private key. Parsing and hashing need only `ring`, so the CLI, mek's server
//! and the proxy can all share this crate.
// Sizes from outside (the CBOR lengths in a receipt) use checked math throughout.
#![deny(clippy::arithmetic_side_effects)]

pub mod attach;
mod cbor;
pub mod check;
pub mod redact;

use cbor::Item;
use ring::digest::{Context, SHA256};
use ring::signature::{ED25519, UnparsedPublicKey};

/// Receipt version 1: an unchained receipt (body keys 1-3).
pub const VERSION_V1: u64 = 1;
/// Receipt version 2: a chained receipt (body keys 1-6, see [`ChainFields`]).
pub const VERSION_V2: u64 = 2;
/// Receipt version 3: a chained receipt cut into Messages parts (body keys 1-6, split 1).
pub const VERSION_V3: u64 = 3;
/// The first receipt version this crate implements (kept for callers that pin "v1").
pub const VERSION: u64 = VERSION_V1;
/// A receipt larger than this is rejected before anything is decoded.
pub const MAX_RECEIPT_BYTES: usize = 262_144;
/// Arrays and maps nested inside one another, the item's own container included.
pub const MAX_NESTING: u8 = 4;
/// Longest `method`, in bytes.
pub const MAX_METHOD_BYTES: usize = 16;
/// Longest `path`, in bytes.
pub const MAX_PATH_BYTES: usize = 2_048;
/// Smallest accepted response status.
pub const STATUS_MIN: u64 = 100;
/// Largest accepted response status.
pub const STATUS_MAX: u64 = 599;
/// `flags` bit 0: the capture holds less than the full exchange.
pub const FLAG_TRUNCATED: u64 = 1;
/// `split` 0 (v1 and v2): whole bodies.
pub const SPLIT_WHOLE_BODIES: u64 = 0;
/// `split` 1 (v3 only): the Messages cut — system prompt, messages and response blocks.
pub const SPLIT_MESSAGES: u64 = 1;
/// Most parts a body may list.
pub const MAX_PARTS: usize = 4_096;
/// Most content bytes one disclosed part may carry.
pub const MAX_CONTENT_BYTES: usize = 33_554_432;
/// Part kind 1: the request body, whole.
pub const PART_KIND_REQUEST_BODY: u64 = 1;
/// Part kind 2: the response body, whole.
pub const PART_KIND_RESPONSE_BODY: u64 = 2;
/// Part kind 3: the system prompt (split 1 only).
pub const PART_KIND_SYSTEM_PROMPT: u64 = 3;
/// Part kind 4: a message (split 1 only).
pub const PART_KIND_MESSAGE: u64 = 4;
/// Part kind 5: a tool call (split 1 only).
pub const PART_KIND_TOOL_CALL: u64 = 5;
/// Part kind 6: a tool result (split 1 only).
pub const PART_KIND_TOOL_RESULT: u64 = 6;
/// Part kind 7: a response block (split 1 only).
pub const PART_KIND_RESPONSE_BLOCK: u64 = 7;
/// Length of an Ed25519 public key (`signer`).
pub const SIGNER_LEN: usize = 32;
/// Length of an Ed25519 signature.
pub const SIGNATURE_LEN: usize = 64;
/// Length of a part commitment.
pub const COMMITMENT_LEN: usize = 32;
/// Length of a chain link: the SHA-256 of the previous receipt's canonical encoding.
pub const CHAIN_HASH_LEN: usize = 32;
/// Length of a per-part salt.
pub const SALT_LEN: usize = 32;
/// Length of a notary's Ed25519 public key, in the identity the provider-proof version names.
pub const NOTARY_KEY_LEN: usize = 32;
/// Longest notary host name, in bytes (a DNS name's limit).
pub const MAX_NOTARY_HOST_BYTES: usize = 253;
/// Domain separator hashed before a part's CBOR array.
pub const PART_DOMAIN: &[u8] = b"reseetz-part-v1\0";
/// Domain separator at the start of every signed message.
pub const RECEIPT_DOMAIN: &[u8] = b"reseetz-receipt\0";

/// Why a receipt was rejected, or a body refused by the writer. Each variant names one rule of
/// `docs/receipt.md`; a rejection is never a partial pass.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    /// Rule 1: the input exceeds [`MAX_RECEIPT_BYTES`].
    #[error("receipt exceeds {MAX_RECEIPT_BYTES} bytes")]
    TooLarge,
    /// Rule 1: the input is empty or truncated, or a length claims more than remains.
    #[error("receipt is empty or truncated")]
    Truncated,
    /// Rule 2: an integer or length is not in its shortest form.
    #[error("integer or length is not in its shortest form")]
    NonShortestHead,
    /// Rule 2: an indefinite length (0x1f) or a reserved argument (28–30).
    #[error("indefinite length or reserved CBOR argument")]
    IndefiniteOrReservedArgument,
    /// Rule 2: a negative integer, tag, float or simple value.
    #[error("CBOR major type outside the receipt profile")]
    UnsupportedMajorType,
    /// Rule 2: text that is not valid UTF-8.
    #[error("text string is not UTF-8")]
    InvalidUtf8,
    /// Rule 2: more than [`MAX_NESTING`] containers nested.
    #[error("nesting is deeper than {MAX_NESTING} containers")]
    NestingTooDeep,
    /// Rule 2: a map key that is not an unsigned integer.
    #[error("map key is not an unsigned integer")]
    MapKeyNotUnsignedInt,
    /// Rule 2: a map key repeated.
    #[error("map key is repeated")]
    DuplicateMapKey,
    /// Rule 2: map keys out of ascending order.
    #[error("map keys are out of order")]
    UnorderedMapKey,
    /// Rule 2: bytes after the one item.
    #[error("bytes after the receipt item")]
    TrailingBytes,
    /// Rules 3 and 6: a map without exactly the fields of its record (named).
    #[error("{0} does not have exactly its specified fields")]
    UnexpectedField(&'static str),
    /// Rules 3 and 6: a field of the wrong type (named).
    #[error("{0} has the wrong type")]
    WrongType(&'static str),
    /// Rules 3 and 7: a byte string of the wrong length (named).
    #[error("{0} has the wrong length")]
    WrongLength(&'static str),
    /// Rule 4: a version this crate does not implement.
    #[error("unknown receipt version {0}")]
    UnknownVersion(u64),
    /// Rule 5: the signature does not verify over the signed message.
    #[error("signature does not verify")]
    BadSignature,
    /// Rule 7: `method` is not 1–16 upper-case ASCII letters.
    #[error("method is outside the format's range")]
    BadMethod,
    /// Rule 7: `path` is not 1–2048 printable ASCII bytes starting with `/`, without `?` or `#`.
    #[error("path is outside the format's range")]
    BadPath,
    /// Rule 7: `status` outside 100–599.
    #[error("status is outside the format's range")]
    BadStatus,
    /// Rule 7: `flags` has a bit other than bit 0 set.
    #[error("flags have a bit set other than truncated")]
    BadFlags,
    /// Rule 7: a `split` the receipt's version does not define (other than 0 in v1/v2, or other
    /// than 1 in a v3-shaped body the writer would build unchained).
    #[error("unsupported split {0}")]
    UnsupportedSplit(u64),
    /// Rule 7: more than [`MAX_PARTS`] parts.
    #[error("more than {MAX_PARTS} parts")]
    TooManyParts,
    /// Rule 7: the parts do not match the split's kinds (split 0: exactly kind 1 then kind 2;
    /// split 1: kinds 3-7 in the Messages cut's order).
    #[error("the parts do not match the split's kinds (split 0: request then response; split 1: kinds 3 to 7 in order)")]
    BadPartKinds,
    /// Size limits: disclosed content over [`MAX_CONTENT_BYTES`], checked before hashing.
    #[error("disclosed content exceeds {MAX_CONTENT_BYTES} bytes")]
    ContentTooLarge,
    /// Rule 8: a disclosure naming an index the receipt does not have.
    #[error("disclosed part index {0} is out of range")]
    DisclosureIndexOutOfRange(usize),
    /// Rule 8: a disclosure naming a kind the part at that index does not have.
    #[error("disclosed part kind does not match the receipt")]
    DisclosureKindMismatch,
    /// Rule 8: the disclosed salt and content do not hash to the commitment at that index.
    #[error("disclosed part does not match its commitment")]
    CommitmentMismatch,
    /// The notary identity's host is not a lowercase DNS name of 1-253 bytes (no normalization).
    #[error("the notary host is not a lowercase DNS name")]
    BadNotaryHost,
    /// Check receipts: the input exceeds [`check::MAX_CHECK_RECEIPT_BYTES`].
    #[error("check receipt exceeds {} bytes", check::MAX_CHECK_RECEIPT_BYTES)]
    CheckTooLarge,
    /// Check receipts: `repository` is not a lowercase `owner/name` (docs/check-receipt.md).
    #[error("repository is not a lowercase owner/name")]
    BadRepository,
    /// Check receipts: `check` is not 1-64 printable ASCII bytes without a space.
    #[error("check name is outside the format's range")]
    BadCheckName,
    /// Attachments: the input exceeds [`attach::MAX_ATTACHMENT_BYTES`].
    #[error("attachment exceeds {} bytes", attach::MAX_ATTACHMENT_BYTES)]
    AttachmentTooLarge,
    /// Attachments: the commit id is not 20 or 32 bytes.
    #[error("commit id is not 20 or 32 bytes")]
    BadCommitId,
    /// Attachments: the receipt digests are not 1 to 16 strictly ascending values.
    #[error("receipt digests are not 1 to {} strictly ascending values", attach::MAX_ATTACHED_RECEIPTS)]
    BadReceiptDigests,
    /// The signer's key is a low-order point: it verifies a signature for any message.
    #[error("signer key is a low-order point")]
    LowOrderSigner,
    /// Attachments: the attacher's key is not one the caller allows.
    #[error("attacher key is not allowed")]
    AttacherNotAllowed,
    /// Attachments: none was given for the change.
    #[error("no attachment for this change")]
    NoAttachment,
    /// Attachments: more than one was given for the change.
    #[error("more than one attachment for this change")]
    AmbiguousAttachment,
    /// Attachments: the attachment names another repository.
    #[error("the attachment is for another repository")]
    AttachedToOtherRepository,
    /// Attachments: the attachment names another commit.
    #[error("the attachment is for another commit")]
    AttachedToOtherCommit,
    /// Attachments: the receipts given are not exactly the set the attachment signed.
    #[error("the receipts are not exactly the ones the attachment covers")]
    ReceiptSetMismatch,
    /// Check receipts: an `outcome` other than 1 (passed) or 2 (failed).
    #[error("unknown check outcome {0}")]
    BadOutcome(u64),
}

/// What was captured about one exchange: the request line without its query, the response
/// status, and the times from the proxy's injected clock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capture {
    /// The request method, e.g. `POST`.
    pub method: String,
    /// The request path, already percent-encoded and without its query.
    pub path: String,
    /// The upstream response status.
    pub status: u64,
    /// When the request arrived, nanoseconds since the Unix epoch.
    pub started_ns: u64,
    /// Nanoseconds from the request's arrival to the end of the response.
    pub elapsed_ns: u64,
    /// Bit 0 ([`FLAG_TRUNCATED`]) only.
    pub flags: u64,
}

impl Capture {
    /// The writer's gate (spec rules 1 and 7 of "Captures the format cannot encode"): the same
    /// predicates the verifier applies, so a writer never issues a receipt its own verifier
    /// rejects. `started_ns` and `elapsed_ns` are `u64` here, so no time can be outside them.
    pub fn validate(&self) -> Result<(), Error> {
        check_method(&self.method)?;
        check_path(&self.path)?;
        check_status(self.status)?;
        check_flags(self.flags)
    }
}

/// One part of a body: what it is, and the commitment to its (not included) content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    /// The part's kind.
    pub kind: u64,
    /// `SHA-256` commitment to the part's content; see [`commitment`].
    pub commitment: [u8; COMMITMENT_LEN],
}

/// The chain fields of a version 2 or 3 receipt (body keys 4-6): where this receipt sits in its
/// signer's chain, the link to the previous receipt, and the capture-store refusals recorded
/// between the previous receipt and this one. Continuity (sequence, link, signer) is a
/// chain-level check ([`verify_chain`]), never a body-level one: a body carries these values
/// as signed claims.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainFields {
    /// Per-signer sequence number: 0 for the first receipt a signer ever writes, then +1 each.
    pub seq: u64,
    /// SHA-256 of the previous receipt's canonical encoding; 32 zero bytes at genesis (seq 0).
    pub prev: [u8; CHAIN_HASH_LEN],
    /// Capture-store refusals between the previous receipt and this one, by the snapshot
    /// semantics of docs/receipt.md ("Version 2: chained receipts").
    pub refused: u64,
}

/// The signed record of one exchange: the capture, how it is split into parts, and the parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    /// The captured exchange metadata.
    pub capture: Capture,
    /// How the capture is divided into parts; 0 in v1 and v2, 1 in v3.
    pub split: u64,
    /// The parts, in capture order.
    pub parts: Vec<Part>,
    /// The chain fields: `None` is version 1 (body keys 1-3), `Some` is version 2 (split 0) or
    /// version 3 (split 1), both with body keys 1-6.
    pub chain: Option<ChainFields>,
}

impl Body {
    /// The verifier's field rules for a whole body, in the verifier's order.
    pub fn validate(&self) -> Result<(), Error> {
        self.capture.validate()?;
        match self.split {
            SPLIT_WHOLE_BODIES => {}
            SPLIT_MESSAGES => {
                // Split 1 exists only in a chained (v3) body: an unchained split-1 body would
                // encode as a v1-shaped body, which defines no such split.
                if self.chain.is_none() {
                    return Err(Error::UnsupportedSplit(self.split));
                }
            }
            other => return Err(Error::UnsupportedSplit(other)),
        }
        if self.parts.len() > MAX_PARTS {
            return Err(Error::TooManyParts);
        }
        if self.split == SPLIT_MESSAGES {
            check_messages_kinds(&self.parts)?;
        } else {
            let [first, second] = self.parts.as_slice() else {
                return Err(Error::BadPartKinds);
            };
            if first.kind != PART_KIND_REQUEST_BODY || second.kind != PART_KIND_RESPONSE_BODY {
                return Err(Error::BadPartKinds);
            }
        }
        Ok(())
    }

    /// The canonical encoding of this body. The fields are validated first, with the
    /// verifier's predicates, so the bytes are never one a verifier would reject.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let capture = &self.capture;
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, if self.chain.is_some() { 6 } else { 3 });
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_head(&mut out, cbor::MAP_BASE, 6);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_text(&mut out, &capture.method);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_text(&mut out, &capture.path);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_uint(&mut out, capture.status);
        cbor::write_head(&mut out, cbor::UINT_BASE, 4);
        cbor::write_uint(&mut out, capture.started_ns);
        cbor::write_head(&mut out, cbor::UINT_BASE, 5);
        cbor::write_uint(&mut out, capture.elapsed_ns);
        cbor::write_head(&mut out, cbor::UINT_BASE, 6);
        cbor::write_uint(&mut out, capture.flags);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_uint(&mut out, self.split);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_head(&mut out, cbor::ARRAY_BASE, cbor::len64(self.parts.len()));
        for part in &self.parts {
            cbor::write_head(&mut out, cbor::MAP_BASE, 2);
            cbor::write_head(&mut out, cbor::UINT_BASE, 1);
            cbor::write_uint(&mut out, part.kind);
            cbor::write_head(&mut out, cbor::UINT_BASE, 2);
            cbor::write_bytes(&mut out, &part.commitment);
        }
        if let Some(chain) = &self.chain {
            cbor::write_head(&mut out, cbor::UINT_BASE, 4);
            cbor::write_uint(&mut out, chain.seq);
            cbor::write_head(&mut out, cbor::UINT_BASE, 5);
            cbor::write_bytes(&mut out, &chain.prev);
            cbor::write_head(&mut out, cbor::UINT_BASE, 6);
            cbor::write_uint(&mut out, chain.refused);
        }
        Ok(out)
    }

    /// Checks a disclosed part against this body's commitment at `index` (spec rule 8): the
    /// part there must have `kind`, and `salt` with `content` must recompute its commitment.
    pub fn check_disclosed(&self, index: usize, kind: u64, salt: &[u8; SALT_LEN], content: &[u8]) -> Result<(), Error> {
        check_parts(&self.parts, index, kind, salt, content)
    }
}

/// A receipt: the version, the decoded body, the signer, its signature, and the exact bytes
/// of the body as signed (kept so a verifier can check the signature before decoding, and so
/// [`Receipt::encode`] re-emits the very bytes that were signed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    /// The receipt version: [`VERSION_V1`], [`VERSION_V2`] or [`VERSION_V3`].
    pub version: u64,
    /// The decoded body.
    pub body: Body,
    /// The 32-byte Ed25519 public key of the signer.
    pub signer: [u8; SIGNER_LEN],
    /// The 64-byte Ed25519 signature over [`signed_message`].
    pub signature: [u8; SIGNATURE_LEN],
    body_bytes: Vec<u8>,
}

impl Receipt {
    /// Builds a receipt for `body`, signed by `signer`: version 1 when `body.chain` is `None`
    /// (split 0), version 2 when it is `Some` with split 0, and version 3 when it is `Some`
    /// with split 1.
    ///
    /// The caller supplies the signature, made with its own key over
    /// `signed_message(version, body_bytes)`: this crate never parses a private key, so the
    /// proxy's key file, a test seed and any future key store all sign the same way, and the
    /// deterministic signature is reproducible byte for byte. The body is validated and
    /// encoded first; a body outside the format is refused here, before anything is signed.
    pub fn build(body: &Body, signer: [u8; SIGNER_LEN], sign: impl FnOnce(&[u8]) -> [u8; SIGNATURE_LEN]) -> Result<Receipt, Error> {
        let body_bytes = body.encode()?;
        let version = if body.chain.is_none() {
            VERSION_V1
        } else if body.split == SPLIT_MESSAGES {
            VERSION_V3
        } else {
            VERSION_V2
        };
        let message = signed_message(version, &body_bytes);
        let signature = sign(&message);
        Ok(Receipt { version, body: body.clone(), signer, signature, body_bytes })
    }

    /// Parses and verifies a receipt, in the spec's order of work: the size limit, the
    /// envelope decode, the version, the signature — all before the body is decoded — then
    /// the body decode and the field rules. Any failure is the [`Error`] naming its rule;
    /// untrusted input never panics.
    pub fn parse(bytes: &[u8]) -> Result<Receipt, Error> {
        if bytes.len() > MAX_RECEIPT_BYTES {
            return Err(Error::TooLarge);
        }
        let envelope = cbor::decode(bytes)?;
        let [version_item, body_item, signer_item, signature_item] = fields(&envelope, "receipt", &[1, 2, 3, 4])?[..] else {
            return Err(Error::UnexpectedField("receipt"));
        };
        let version = uint(version_item, "version")?;
        if version != VERSION_V1 && version != VERSION_V2 && version != VERSION_V3 {
            return Err(Error::UnknownVersion(version));
        }
        let body_bytes = match body_item {
            Item::Bytes(b) => b.clone(),
            _ => return Err(Error::WrongType("body")),
        };
        let mut signer = [0u8; SIGNER_LEN];
        signer.copy_from_slice(bytes_of(signer_item, "signer", SIGNER_LEN)?);
        let mut signature = [0u8; SIGNATURE_LEN];
        signature.copy_from_slice(bytes_of(signature_item, "signature", SIGNATURE_LEN)?);
        let message = signed_message(version, &body_bytes);
        verify_signature(&signer, &message, &signature)?;

        let decoded = cbor::decode(&body_bytes)?;
        // The version dispatches the body shape: v1 is exactly keys 1-3, v2 and v3 exactly 1-6.
        // A version/body mismatch is an unexpected-field rejection like any other.
        let body_fields =
            if version == VERSION_V1 { fields(&decoded, "body", &[1, 2, 3])? } else { fields(&decoded, "body", &[1, 2, 3, 4, 5, 6])? };
        let (capture_item, split_item, parts_item) = (body_fields[0], body_fields[1], body_fields[2]);
        let [method_item, path_item, status_item, started_item, elapsed_item, flags_item] =
            fields(capture_item, "capture", &[1, 2, 3, 4, 5, 6])?[..]
        else {
            return Err(Error::UnexpectedField("capture"));
        };
        let method = text(method_item, "method")?;
        let path = text(path_item, "path")?;
        check_method(method)?;
        check_path(path)?;
        let status = uint(status_item, "status")?;
        check_status(status)?;
        let started_ns = uint(started_item, "started_ns")?;
        let elapsed_ns = uint(elapsed_item, "elapsed_ns")?;
        let flags = uint(flags_item, "flags")?;
        check_flags(flags)?;
        let split = uint(split_item, "split")?;
        // The version also dispatches the split: v3 is split 1 only (a v3 body with split 0 is
        // a version/shape mismatch); v1 and v2 keep split 0 only, as before.
        if version == VERSION_V3 {
            if split != SPLIT_MESSAGES {
                return Err(Error::UnexpectedField("body"));
            }
        } else if split != SPLIT_WHOLE_BODIES {
            return Err(Error::UnsupportedSplit(split));
        }
        let Item::Array(part_items) = parts_item else {
            return Err(Error::WrongType("parts"));
        };
        if part_items.len() > MAX_PARTS {
            return Err(Error::TooManyParts);
        }
        let mut parts = Vec::new();
        for part_item in part_items {
            let [kind_item, commitment_item] = fields(part_item, "part", &[1, 2])?[..] else {
                return Err(Error::UnexpectedField("part"));
            };
            let mut commitment = [0u8; COMMITMENT_LEN];
            commitment.copy_from_slice(bytes_of(commitment_item, "part commitment", COMMITMENT_LEN)?);
            let kind = uint(kind_item, "part kind")?;
            parts.push(Part { kind, commitment });
        }
        if version == VERSION_V3 {
            check_messages_kinds(&parts)?;
        } else {
            let [first, second] = parts.as_slice() else {
                return Err(Error::BadPartKinds);
            };
            if first.kind != PART_KIND_REQUEST_BODY || second.kind != PART_KIND_RESPONSE_BODY {
                return Err(Error::BadPartKinds);
            }
        }
        // Chain fields (v2 and v3 only): seq and refused are any u64 at parse; whether seq is
        // continuous and prev links is a chain-level check ([`verify_chain`]), not this one's.
        let chain = if version == VERSION_V1 {
            None
        } else {
            let seq = uint(body_fields[3], "seq")?;
            let mut prev = [0u8; CHAIN_HASH_LEN];
            prev.copy_from_slice(bytes_of(body_fields[4], "prev", CHAIN_HASH_LEN)?);
            let refused = uint(body_fields[5], "refused")?;
            Some(ChainFields { seq, prev, refused })
        };
        let body = Body {
            capture: Capture { method: method.to_owned(), path: path.to_owned(), status, started_ns, elapsed_ns, flags },
            split,
            parts,
            chain,
        };
        Ok(Receipt { version, body, signer, signature, body_bytes })
    }

    /// The canonical encoding of this receipt: the envelope around the exact signed body
    /// bytes. For a parsed receipt this is the input, byte for byte.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 4);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_uint(&mut out, self.version);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_bytes(&mut out, &self.body_bytes);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_bytes(&mut out, &self.signer);
        cbor::write_head(&mut out, cbor::UINT_BASE, 4);
        cbor::write_bytes(&mut out, &self.signature);
        out
    }

    /// The exact bytes of the body, as signed. A verifier checks the signature over these
    /// before decoding them (which [`Receipt::parse`] has already done).
    pub fn body_bytes(&self) -> &[u8] {
        &self.body_bytes
    }

    /// The chain link the next receipt in this signer's chain carries as its `prev`:
    /// SHA-256 of this receipt's canonical encoding (the whole envelope).
    pub fn chain_hash(&self) -> [u8; CHAIN_HASH_LEN] {
        let mut out = [0u8; CHAIN_HASH_LEN];
        out.copy_from_slice(ring::digest::digest(&SHA256, &self.encode()).as_ref());
        out
    }

    /// Checks a disclosed part against this receipt (spec rule 8); see
    /// [`Body::check_disclosed`].
    pub fn check_disclosed(&self, index: usize, kind: u64, salt: &[u8; SALT_LEN], content: &[u8]) -> Result<(), Error> {
        self.body.check_disclosed(index, kind, salt, content)
    }
}

/// One way a run of receipts is not a chain. Each problem invalidates the run; recorded
/// refusal gaps ([`ChainGap`]) do not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChainProblem {
    /// The receipt at `index` was signed by a different key than the run's first receipt.
    #[error("receipt {index} has a different signer than the first receipt in the run")]
    MixedSigner {
        /// Position of the receipt in the caller's slice.
        index: usize,
    },
    /// The receipt at `index` is version 1: it carries no chain fields, so it cannot be chained.
    #[error("receipt {index} is unchained (version 1)")]
    Unchained {
        /// Position of the receipt in the caller's slice.
        index: usize,
    },
    /// The sequence jumped: `expected` should have followed, but `found` came next, so the
    /// receipts between them are missing from the run.
    #[error("missing seq {expected} (expected seq {expected} after the previous receipt, found seq {found})")]
    MissingSeq {
        /// The first missing sequence number.
        expected: u64,
        /// The sequence number that came instead.
        found: u64,
    },
    /// The same sequence number as the previous receipt, again.
    #[error("repeated seq {seq}")]
    RepeatedSeq {
        /// The repeated sequence number.
        seq: u64,
    },
    /// A sequence number below the previous receipt's, other than a repeat: the run is out of order.
    #[error("out-of-order seq {found} (expected seq {expected} after the previous receipt)")]
    OutOfOrderSeq {
        /// The sequence number that should have followed.
        expected: u64,
        /// The sequence number that came instead.
        found: u64,
    },
    /// This receipt's `prev` is not SHA-256 of the previous receipt in the run (or, at seq 0,
    /// not the 32 genesis zero bytes).
    #[error("broken prev link at seq {seq}")]
    BrokenPrevLink {
        /// The sequence number of the receipt whose link is broken.
        seq: u64,
    },
}

/// One recorded refusal gap: a receipt whose `refused` is non-zero. Reported, never
/// invalidating on its own (spec: "Version 2: chained receipts").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainGap {
    /// The sequence number after which the gap falls: the previous receipt's seq in the run,
    /// or, for the run's first receipt, `seq - 1` for a window and `None` (before genesis)
    /// at seq 0.
    pub after_seq: Option<u64>,
    /// The sequence number of the receipt carrying the `refused` count.
    pub seq: u64,
    /// How many exchanges the capture store refused between the previous receipt and `seq`.
    pub refused: u64,
}

/// What [`verify_chain`] found in a run of receipts, in the caller's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChainReport {
    /// Every linkage, sequence or signer problem found; empty means the run is a chain.
    pub problems: Vec<ChainProblem>,
    /// Every recorded refusal gap, in run order.
    pub gaps: Vec<ChainGap>,
    /// The sum of every receipt's `refused` field (saturating).
    pub total_refused: u64,
}

impl ChainReport {
    /// Whether the run is a valid chain: no problems. Recorded gaps alone stay valid.
    pub fn is_valid(&self) -> bool {
        self.problems.is_empty()
    }
}

/// Verifies a run of receipts as one signer's chain, in the caller's order (never sorted).
///
/// Valid iff: every receipt has the same signer; every receipt is chained (version 2 or 3,
/// split 0 or 1 — both carry chain fields and chain together); `seq` increases
/// by exactly 1 each step; each `prev` equals SHA-256 of the previous receipt-in-slice's
/// canonical encoding; and a first receipt at seq 0 carries the 32 genesis zero bytes as
/// `prev`. A run starting above seq 0 is a window: its first `prev` cannot be checked and is
/// not a problem. Each receipt with `refused > 0` is reported as a gap ([`ChainGap`]) and
/// summed into `total_refused`; gaps are reported, not invalidating. An empty run has no
/// problems and no gaps. Never panics on any slice of parsed receipts.
pub fn verify_chain(receipts: &[Receipt]) -> ChainReport {
    let mut report = ChainReport::default();
    let first_signer = receipts.first().map(|r| r.signer);
    // The previous chained receipt in the slice: its seq and its chain hash, for the next link.
    let mut previous: Option<(u64, [u8; CHAIN_HASH_LEN])> = None;
    for (index, receipt) in receipts.iter().enumerate() {
        if first_signer.is_some_and(|signer| receipt.signer != signer) {
            report.problems.push(ChainProblem::MixedSigner { index });
        }
        let Some(chain) = &receipt.body.chain else {
            report.problems.push(ChainProblem::Unchained { index });
            continue;
        };
        report.total_refused = report.total_refused.saturating_add(chain.refused);
        if chain.refused > 0 {
            let after_seq = match previous {
                Some((prev_seq, _)) => Some(prev_seq),
                None => chain.seq.checked_sub(1),
            };
            report.gaps.push(ChainGap { after_seq, refused: chain.refused, seq: chain.seq });
        }
        match previous {
            None => {
                // First chained receipt in the slice: genesis must link to the zero bytes; a
                // window (seq > 0) has nothing local to check its prev against.
                if chain.seq == 0 && chain.prev != [0u8; CHAIN_HASH_LEN] {
                    report.problems.push(ChainProblem::BrokenPrevLink { seq: chain.seq });
                }
            }
            Some((prev_seq, prev_hash)) => {
                match prev_seq.checked_add(1) {
                    Some(expected) if chain.seq == expected => {}
                    Some(_) if chain.seq == prev_seq => report.problems.push(ChainProblem::RepeatedSeq { seq: chain.seq }),
                    Some(expected) if chain.seq > expected => {
                        report.problems.push(ChainProblem::MissingSeq { expected, found: chain.seq });
                    }
                    Some(expected) => report.problems.push(ChainProblem::OutOfOrderSeq { expected, found: chain.seq }),
                    None => report.problems.push(ChainProblem::OutOfOrderSeq { expected: u64::MAX, found: chain.seq }),
                }
                if chain.prev != prev_hash {
                    report.problems.push(ChainProblem::BrokenPrevLink { seq: chain.seq });
                }
            }
        }
        previous = Some((chain.seq, receipt.chain_hash()));
    }
    report
}

/// Who attested a provider proof: the notary's host name and Ed25519 public key, the identity a
/// verifier allowlists (docs/receipt.md, "The notary's identity"). The decision is
/// verifier-chosen trust: a verifier accepts only notaries on its own list, so a notary the user
/// runs proves nothing to a reviewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotaryIdentity {
    /// The notary's host name, lowercase DNS form (1-253 bytes, labels of 1-63).
    pub host: String,
    /// The notary's Ed25519 public key.
    pub public_key: [u8; NOTARY_KEY_LEN],
}

impl NotaryIdentity {
    /// Checks the host against the spec's range. The key is 32 bytes by its type.
    pub fn validate(&self) -> Result<(), Error> {
        check_notary_host(&self.host)
    }

    /// The canonical encoding: one CBOR map of the profile with keys 1 (host, text) and 2
    /// (public key, 32 bytes).
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        self.validate()?;
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 2);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_text(&mut out, &self.host);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_bytes(&mut out, &self.public_key);
        Ok(out)
    }

    /// Parses exactly what [`encode`](Self::encode) writes: one map with keys 1 and 2, a host in
    /// range and a 32-byte key, and nothing after it. Never panics on any input.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let item = cbor::decode(bytes)?;
        let fields = fields(&item, "notary", &[1, 2])?;
        let [host_item, key_item] = fields[..] else {
            return Err(Error::UnexpectedField("notary"));
        };
        let host = text(host_item, "notary host")?.to_owned();
        check_notary_host(&host)?;
        let mut public_key = [0u8; NOTARY_KEY_LEN];
        public_key.copy_from_slice(bytes_of(key_item, "notary public key", NOTARY_KEY_LEN)?);
        Ok(NotaryIdentity { host, public_key })
    }
}

/// Whether `host` is a lowercase DNS name: 1-253 bytes, labels of 1-63 of lowercase letters,
/// digits and `-`, no label starting or ending with `-`, no empty label. A writer refuses anything
/// else; it never lowercases or otherwise normalizes (docs/receipt.md).
fn check_notary_host(host: &str) -> Result<(), Error> {
    let ascii = host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    let labels = host.split('.').all(|label| (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-'));
    if (1..=MAX_NOTARY_HOST_BYTES).contains(&host.len()) && ascii && labels { Ok(()) } else { Err(Error::BadNotaryHost) }
}

/// The message a receipt signature covers:
/// `"reseetz-receipt" 0x00 || cbor(version) || body`.
pub fn signed_message(version: u64, body_bytes: &[u8]) -> Vec<u8> {
    let mut message = Vec::new();
    message.extend(RECEIPT_DOMAIN);
    cbor::write_uint(&mut message, version);
    message.extend(body_bytes);
    message
}

/// The commitment to one part's content:
/// `SHA-256("reseetz-part-v1" 0x00 || cbor([kind, index, salt, content]))`.
///
/// `kind` binds the part to what it is, `index` (its position in `parts`, from 0) binds it to
/// where it is, and the fresh per-part `salt` makes a hidden part unguessable. The content is
/// hashed in place, never copied. Callers disclosing content check it against
/// [`MAX_CONTENT_BYTES`] first (see [`Receipt::check_disclosed`]).
pub fn commitment(kind: u64, index: u64, salt: &[u8; SALT_LEN], content: &[u8]) -> [u8; COMMITMENT_LEN] {
    let mut hasher = Context::new(&SHA256);
    hasher.update(PART_DOMAIN);
    let mut head = Vec::new();
    cbor::write_head(&mut head, cbor::ARRAY_BASE, 4);
    cbor::write_uint(&mut head, kind);
    cbor::write_uint(&mut head, index);
    cbor::write_bytes(&mut head, salt);
    cbor::write_head(&mut head, cbor::BYTES_BASE, cbor::len64(content.len()));
    hasher.update(&head);
    hasher.update(content);
    let mut out = [0u8; COMMITMENT_LEN];
    out.copy_from_slice(hasher.finish().as_ref());
    out
}

/// Checks a disclosure against a body's parts (spec rule 8): `content` over
/// [`MAX_CONTENT_BYTES`] is refused before it is hashed, the index must exist, the part there
/// must have `kind`, and `salt` with `content` must recompute its commitment.
pub fn check_disclosed(body: &Body, index: usize, kind: u64, salt: &[u8; SALT_LEN], content: &[u8]) -> Result<(), Error> {
    check_parts(&body.parts, index, kind, salt, content)
}

fn check_parts(parts: &[Part], index: usize, kind: u64, salt: &[u8; SALT_LEN], content: &[u8]) -> Result<(), Error> {
    if content.len() > MAX_CONTENT_BYTES {
        return Err(Error::ContentTooLarge);
    }
    let part = parts.get(index).ok_or(Error::DisclosureIndexOutOfRange(index))?;
    if part.kind != kind {
        return Err(Error::DisclosureKindMismatch);
    }
    let index64 = u64::try_from(index).unwrap_or(u64::MAX);
    if commitment(kind, index64, salt, content) != part.commitment {
        return Err(Error::CommitmentMismatch);
    }
    Ok(())
}

/// The kind rules of split 1 (v3, docs/receipt.md "Version 3"): at least one part, every kind in
/// 3..=7, kind 3 (system prompt) at most once and only at index 0, and kind 7s (response blocks)
/// forming a suffix — no non-7 part after the first 7.
fn check_messages_kinds(parts: &[Part]) -> Result<(), Error> {
    if parts.is_empty() {
        return Err(Error::BadPartKinds);
    }
    let mut in_response = false;
    for (index, part) in parts.iter().enumerate() {
        match part.kind {
            PART_KIND_SYSTEM_PROMPT => {
                if index != 0 {
                    return Err(Error::BadPartKinds);
                }
            }
            PART_KIND_MESSAGE | PART_KIND_TOOL_CALL | PART_KIND_TOOL_RESULT => {
                if in_response {
                    return Err(Error::BadPartKinds);
                }
            }
            PART_KIND_RESPONSE_BLOCK => in_response = true,
            _ => return Err(Error::BadPartKinds),
        }
    }
    Ok(())
}

fn check_method(method: &str) -> Result<(), Error> {
    if (1..=MAX_METHOD_BYTES).contains(&method.len()) && method.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(())
    } else {
        Err(Error::BadMethod)
    }
}

fn check_path(path: &str) -> Result<(), Error> {
    let printable = path.bytes().all(|b| b.is_ascii_graphic() && b != b'?' && b != b'#');
    if (1..=MAX_PATH_BYTES).contains(&path.len()) && path.starts_with('/') && printable { Ok(()) } else { Err(Error::BadPath) }
}

fn check_status(status: u64) -> Result<(), Error> {
    if (STATUS_MIN..=STATUS_MAX).contains(&status) { Ok(()) } else { Err(Error::BadStatus) }
}

fn check_flags(flags: u64) -> Result<(), Error> {
    if flags & !FLAG_TRUNCATED == 0 { Ok(()) } else { Err(Error::BadFlags) }
}

/// The fields of a map in key order, each required to be exactly `keys`.
fn fields<'a>(item: &'a Item, context: &'static str, keys: &[u64]) -> Result<Vec<&'a Item>, Error> {
    let Item::Map(entries) = item else {
        return Err(Error::WrongType(context));
    };
    if entries.len() != keys.len() || !entries.iter().map(|(k, _)| *k).eq(keys.iter().copied()) {
        return Err(Error::UnexpectedField(context));
    }
    Ok(entries.iter().map(|(_, v)| v).collect())
}

fn uint(item: &Item, field: &'static str) -> Result<u64, Error> {
    match item {
        Item::Uint(n) => Ok(*n),
        _ => Err(Error::WrongType(field)),
    }
}

fn text<'a>(item: &'a Item, field: &'static str) -> Result<&'a str, Error> {
    match item {
        Item::Text(t) => Ok(t),
        _ => Err(Error::WrongType(field)),
    }
}

fn bytes_of<'a>(item: &'a Item, field: &'static str, len: usize) -> Result<&'a [u8], Error> {
    match item {
        Item::Bytes(b) if b.len() == len => Ok(b),
        Item::Bytes(_) => Err(Error::WrongLength(field)),
        _ => Err(Error::WrongType(field)),
    }
}

/// The 14 encodings of the eight small-order Ed25519 points: the canonical ones and those with the sign
/// bit or a non-canonical `y`. A key from this list verifies a signature (R = the key, S = 0) for any
/// message, so no signature under it says anything.
const LOW_ORDER_KEYS: &[&str] = &[
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0000000000000000000000000000000000000000000000000000000000000080",
    "0100000000000000000000000000000000000000000000000000000000000000",
    "0100000000000000000000000000000000000000000000000000000000000080",
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc85",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa",
    "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
    "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
    "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
];

/// Verifies an Ed25519 signature, refusing a low-order key first.
pub(crate) fn verify_signature(signer: &[u8; SIGNER_LEN], message: &[u8], signature: &[u8; SIGNATURE_LEN]) -> Result<(), Error> {
    let hex: String = signer.iter().map(|b| format!("{b:02x}")).collect();
    if LOW_ORDER_KEYS.contains(&hex.as_str()) {
        return Err(Error::LowOrderSigner);
    }
    UnparsedPublicKey::new(&ED25519, signer).verify(message, signature).map_err(|_| Error::BadSignature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::path::PathBuf;
    use std::time::Duration;

    fn keypair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("32-byte seed")
    }

    fn pubkey_array(pair: &Ed25519KeyPair) -> [u8; SIGNER_LEN] {
        let mut out = [0u8; SIGNER_LEN];
        out.copy_from_slice(pair.public_key().as_ref());
        out
    }

    fn sig_array(pair: &Ed25519KeyPair, message: &[u8]) -> [u8; SIGNATURE_LEN] {
        let mut out = [0u8; SIGNATURE_LEN];
        out.copy_from_slice(pair.sign(message).as_ref());
        out
    }

    fn nanos(d: Duration) -> u64 {
        u64::try_from(d.as_nanos()).expect("fits in 64 bits")
    }

    fn valid_body() -> Body {
        Body {
            capture: Capture { method: "POST".into(), path: "/v1/messages".into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 },
            split: 0,
            parts: vec![
                Part { kind: PART_KIND_REQUEST_BODY, commitment: [0u8; COMMITMENT_LEN] },
                Part { kind: PART_KIND_RESPONSE_BODY, commitment: [0u8; COMMITMENT_LEN] },
            ],
            chain: None,
        }
    }

    /// A body encoded without the writer's checks, for receipts a verifier must reject only
    /// after the signature: exactly the shapes the field rules exist to refuse.
    struct Raw<'a> {
        method: &'a str,
        path: &'a str,
        status: u64,
        flags: u64,
        split: u64,
        kinds: &'a [u64],
        extra_capture_field: bool,
        commitment_len: usize,
    }

    fn raw_good() -> Raw<'static> {
        Raw {
            method: "POST",
            path: "/v1/messages",
            status: 200,
            flags: 0,
            split: 0,
            kinds: &[1, 2],
            extra_capture_field: false,
            commitment_len: COMMITMENT_LEN,
        }
    }

    impl Raw<'_> {
        fn encode(&self) -> Vec<u8> {
            let mut out = Vec::new();
            cbor::write_head(&mut out, cbor::MAP_BASE, 3);
            cbor::write_head(&mut out, cbor::UINT_BASE, 1);
            cbor::write_head(&mut out, cbor::MAP_BASE, if self.extra_capture_field { 7 } else { 6 });
            cbor::write_head(&mut out, cbor::UINT_BASE, 1);
            cbor::write_text(&mut out, self.method);
            cbor::write_head(&mut out, cbor::UINT_BASE, 2);
            cbor::write_text(&mut out, self.path);
            cbor::write_head(&mut out, cbor::UINT_BASE, 3);
            cbor::write_uint(&mut out, self.status);
            cbor::write_head(&mut out, cbor::UINT_BASE, 4);
            cbor::write_uint(&mut out, 0);
            cbor::write_head(&mut out, cbor::UINT_BASE, 5);
            cbor::write_uint(&mut out, 0);
            cbor::write_head(&mut out, cbor::UINT_BASE, 6);
            cbor::write_uint(&mut out, self.flags);
            if self.extra_capture_field {
                cbor::write_head(&mut out, cbor::UINT_BASE, 7);
                cbor::write_uint(&mut out, 0);
            }
            cbor::write_head(&mut out, cbor::UINT_BASE, 2);
            cbor::write_uint(&mut out, self.split);
            cbor::write_head(&mut out, cbor::UINT_BASE, 3);
            cbor::write_head(&mut out, cbor::ARRAY_BASE, cbor::len64(self.kinds.len()));
            for kind in self.kinds {
                cbor::write_head(&mut out, cbor::MAP_BASE, 2);
                cbor::write_head(&mut out, cbor::UINT_BASE, 1);
                cbor::write_uint(&mut out, *kind);
                cbor::write_head(&mut out, cbor::UINT_BASE, 2);
                cbor::write_bytes(&mut out, &vec![0u8; self.commitment_len]);
            }
            out
        }
    }

    /// An envelope around raw body bytes, validly signed under `version`, whatever the body
    /// holds — so a rejection can only come from the rule under test.
    fn sign_raw(body_bytes: &[u8], version: u64, pair: &Ed25519KeyPair) -> Vec<u8> {
        let message = signed_message(version, body_bytes);
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 4);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_uint(&mut out, version);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_bytes(&mut out, body_bytes);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_bytes(&mut out, &pubkey_array(pair));
        cbor::write_head(&mut out, cbor::UINT_BASE, 4);
        cbor::write_bytes(&mut out, &sig_array(pair, &message));
        out
    }

    fn sign_raw_body(raw: &Raw<'_>, version: u64) -> Vec<u8> {
        sign_raw(&raw.encode(), version, &keypair(1))
    }

    /// A chained (keys 1-6) raw body with the given split and part kinds, encoded without the
    /// writer's checks, for receipts a verifier must reject only after the signature.
    fn encode_raw_chained(split: u64, kinds: &[u64]) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 6);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_head(&mut out, cbor::MAP_BASE, 6);
        for (key, text) in [(1u64, Some("POST")), (2, Some("/v1/messages"))] {
            cbor::write_head(&mut out, cbor::UINT_BASE, key);
            cbor::write_text(&mut out, text.expect("text"));
        }
        for key in [3u64, 4, 5, 6] {
            cbor::write_head(&mut out, cbor::UINT_BASE, key);
            cbor::write_uint(&mut out, if key == 3 { 200 } else { 0 });
        }
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_uint(&mut out, split);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_head(&mut out, cbor::ARRAY_BASE, cbor::len64(kinds.len()));
        for kind in kinds {
            cbor::write_head(&mut out, cbor::MAP_BASE, 2);
            cbor::write_head(&mut out, cbor::UINT_BASE, 1);
            cbor::write_uint(&mut out, *kind);
            cbor::write_head(&mut out, cbor::UINT_BASE, 2);
            cbor::write_bytes(&mut out, &[0u8; COMMITMENT_LEN]);
        }
        cbor::write_head(&mut out, cbor::UINT_BASE, 4);
        cbor::write_uint(&mut out, 0);
        cbor::write_head(&mut out, cbor::UINT_BASE, 5);
        cbor::write_bytes(&mut out, &[0u8; CHAIN_HASH_LEN]);
        cbor::write_head(&mut out, cbor::UINT_BASE, 6);
        cbor::write_uint(&mut out, 0);
        out
    }

    fn sign_raw_chained(split: u64, kinds: &[u64], version: u64) -> Vec<u8> {
        sign_raw(&encode_raw_chained(split, kinds), version, &keypair(1))
    }

    /// Wraps `body_bytes` in an envelope carrying an existing signature. Used to show that a
    /// body edited after signing (a redacted or reordered copy) is rejected under the old
    /// signature.
    fn envelope(version: u64, body_bytes: &[u8], signer: &[u8; SIGNER_LEN], signature: &[u8; SIGNATURE_LEN]) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 4);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_uint(&mut out, version);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_bytes(&mut out, body_bytes);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_bytes(&mut out, signer);
        cbor::write_head(&mut out, cbor::UINT_BASE, 4);
        cbor::write_bytes(&mut out, signature);
        out
    }

    /// Encodes a body without the writer's checks, for tests that build the signed bytes of an
    /// edited body (parts removed, replaced or reordered) that the writer would refuse.
    fn encode_body_unchecked(body: &Body) -> Vec<u8> {
        let capture = &body.capture;
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, if body.chain.is_some() { 6 } else { 3 });
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_head(&mut out, cbor::MAP_BASE, 6);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_text(&mut out, &capture.method);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_text(&mut out, &capture.path);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_uint(&mut out, capture.status);
        cbor::write_head(&mut out, cbor::UINT_BASE, 4);
        cbor::write_uint(&mut out, capture.started_ns);
        cbor::write_head(&mut out, cbor::UINT_BASE, 5);
        cbor::write_uint(&mut out, capture.elapsed_ns);
        cbor::write_head(&mut out, cbor::UINT_BASE, 6);
        cbor::write_uint(&mut out, capture.flags);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_uint(&mut out, body.split);
        cbor::write_head(&mut out, cbor::UINT_BASE, 3);
        cbor::write_head(&mut out, cbor::ARRAY_BASE, cbor::len64(body.parts.len()));
        for part in &body.parts {
            cbor::write_head(&mut out, cbor::MAP_BASE, 2);
            cbor::write_head(&mut out, cbor::UINT_BASE, 1);
            cbor::write_uint(&mut out, part.kind);
            cbor::write_head(&mut out, cbor::UINT_BASE, 2);
            cbor::write_bytes(&mut out, &part.commitment);
        }
        if let Some(chain) = &body.chain {
            cbor::write_head(&mut out, cbor::UINT_BASE, 4);
            cbor::write_uint(&mut out, chain.seq);
            cbor::write_head(&mut out, cbor::UINT_BASE, 5);
            cbor::write_bytes(&mut out, &chain.prev);
            cbor::write_head(&mut out, cbor::UINT_BASE, 6);
            cbor::write_uint(&mut out, chain.refused);
        }
        out
    }

    struct Example {
        file: &'static str,
        seed: u8,
        request_body: &'static [u8],
        response_body: &'static [u8],
        status: u64,
        started: Duration,
        elapsed: Duration,
        flags: u64,
        salts: [[u8; SALT_LEN]; 2],
    }

    fn examples() -> Vec<Example> {
        vec![
            Example {
                file: "complete-exchange.hex",
                seed: 1,
                request_body: br#"{"model":"claude-sonnet-5-5","max_tokens":16,"messages":[{"role":"user","content":"Say hi."}]}"#,
                response_body: br#"{"id":"msg_01","type":"message","role":"assistant","content":[{"type":"text","text":"Hi."}],"stop_reason":"end_turn"}"#,
                status: 200,
                started: Duration::new(1_780_000_000, 250_000_000),
                elapsed: Duration::from_millis(1_250),
                flags: 0,
                salts: [[0x11; SALT_LEN], [0x22; SALT_LEN]],
            },
            Example {
                file: "truncated-exchange.hex",
                seed: 2,
                request_body: br#"{"model":"claude-sonnet-5-5","max_tokens":16,"stream":true,"messages":[]}"#,
                response_body: b"event: message_start\ndata: {\"type\":\"message_start\"",
                status: 200,
                started: Duration::new(1_780_000_100, 0),
                elapsed: Duration::from_secs(40),
                flags: FLAG_TRUNCATED,
                salts: [[0x33; SALT_LEN], [0x44; SALT_LEN]],
            },
        ]
    }

    fn expected_body(ex: &Example) -> Body {
        Body {
            capture: Capture {
                method: "POST".into(),
                path: "/v1/messages".into(),
                status: ex.status,
                started_ns: nanos(ex.started),
                elapsed_ns: nanos(ex.elapsed),
                flags: ex.flags,
            },
            split: 0,
            parts: vec![
                Part { kind: PART_KIND_REQUEST_BODY, commitment: commitment(PART_KIND_REQUEST_BODY, 0, &ex.salts[0], ex.request_body) },
                Part { kind: PART_KIND_RESPONSE_BODY, commitment: commitment(PART_KIND_RESPONSE_BODY, 1, &ex.salts[1], ex.response_body) },
            ],
            chain: None,
        }
    }

    fn read_hex(file: &str) -> Vec<u8> {
        let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
        let path = dir.join("../../docs/receipt-examples").join(file);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let text = text.strip_suffix('\n').unwrap_or(&text);
        assert!(
            text.len().is_multiple_of(2) && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "{file}: one line of lowercase hex"
        );
        text.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let s = std::str::from_utf8(pair.as_slice()).expect("hex is ASCII");
                u8::from_str_radix(s, 16).expect("hex")
            })
            .collect()
    }

    #[test]
    fn worked_examples_parse_and_rebuild_byte_for_byte() {
        for ex in examples() {
            let bytes = read_hex(ex.file);
            let parsed = Receipt::parse(&bytes).expect("worked example verifies");
            let pair = keypair(ex.seed);
            let body = expected_body(&ex);
            assert_eq!(parsed.version, VERSION, "{}", ex.file);
            assert_eq!(parsed.body, body, "{}", ex.file);
            assert_eq!(parsed.signer, pubkey_array(&pair), "{}", ex.file);
            assert_eq!(parsed.body_bytes(), body.encode().expect("encodable").as_slice(), "{}", ex.file);
            assert_eq!(parsed.encode(), bytes, "{}: parse then encode is the input", ex.file);
            let rebuilt = Receipt::build(&body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("encodable");
            assert_eq!(rebuilt.encode(), bytes, "{}: rebuild from the spec's inputs", ex.file);
            assert_eq!(rebuilt, parsed, "{}", ex.file);
        }
    }

    fn build_signed(body: &Body, seed: u8) -> Receipt {
        let pair = keypair(seed);
        Receipt::build(body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("body builds")
    }

    /// A chain of three receipts (seq 0, 1, 2) under one seed, linked by `prev`, with the
    /// given `refused` count on each.
    fn chain_of_three(refused: [u64; 3], seed: u8) -> Vec<Receipt> {
        let mut body0 = valid_body();
        body0.chain = Some(ChainFields { seq: 0, prev: [0u8; CHAIN_HASH_LEN], refused: refused[0] });
        let r0 = build_signed(&body0, seed);
        let mut body1 = valid_body();
        body1.chain = Some(ChainFields { seq: 1, prev: r0.chain_hash(), refused: refused[1] });
        let r1 = build_signed(&body1, seed);
        let mut body2 = valid_body();
        body2.chain = Some(ChainFields { seq: 2, prev: r1.chain_hash(), refused: refused[2] });
        let r2 = build_signed(&body2, seed);
        vec![r0, r1, r2]
    }

    #[test]
    fn chained_genesis_golden_parses_and_rebuilds_byte_for_byte() {
        let exs = examples();
        let ex = &exs[0];
        let mut body = expected_body(ex);
        body.chain = Some(ChainFields { seq: 0, prev: [0u8; CHAIN_HASH_LEN], refused: 0 });
        let bytes = read_hex("chained-exchange.hex");
        let parsed = Receipt::parse(&bytes).expect("chained golden verifies");
        let pair = keypair(ex.seed);
        assert_eq!(parsed.version, VERSION_V2);
        assert_eq!(parsed.body, body);
        assert_eq!(parsed.signer, pubkey_array(&pair));
        assert_eq!(parsed.encode(), bytes, "parse then encode is the input");
        let rebuilt = Receipt::build(&body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("encodable");
        assert_eq!(rebuilt.encode(), bytes, "rebuild from the spec's inputs");
        assert_eq!(rebuilt.chain_hash(), parsed.chain_hash());
    }

    /// The cut-exchange golden's inputs: seed-`0x01` key, fixed salts, and explicit
    /// `(kind, content)` parts whose contents are the compact serializations of their values.
    fn cut_exchange_body() -> Body {
        let parts_input: [(u64, &[u8]); 5] = [
            (PART_KIND_SYSTEM_PROMPT, br#""You are helpful.""#),
            (PART_KIND_MESSAGE, br#"{"content":"Say hi.","role":"user"}"#),
            (PART_KIND_TOOL_CALL, br#"{"id":"toolu_1","input":{"q":1},"name":"lookup","type":"tool_use"}"#),
            (PART_KIND_TOOL_RESULT, br#"{"content":"42","tool_use_id":"toolu_1","type":"tool_result"}"#),
            (PART_KIND_RESPONSE_BLOCK, br#"{"text":"Hi.","type":"text"}"#),
        ];
        let salts: [[u8; SALT_LEN]; 5] = [[0x55; SALT_LEN], [0x66; SALT_LEN], [0x77; SALT_LEN], [0x88; SALT_LEN], [0x99; SALT_LEN]];
        let parts = parts_input
            .iter()
            .enumerate()
            .map(|(i, (kind, content))| {
                let index = u64::try_from(i).expect("small index");
                Part { kind: *kind, commitment: commitment(*kind, index, &salts[i], content) }
            })
            .collect();
        let exs = examples();
        let ex = &exs[0];
        Body {
            capture: Capture {
                method: "POST".into(),
                path: "/v1/messages".into(),
                status: ex.status,
                started_ns: nanos(ex.started),
                elapsed_ns: nanos(ex.elapsed),
                flags: ex.flags,
            },
            split: SPLIT_MESSAGES,
            parts,
            chain: Some(ChainFields { seq: 0, prev: [0u8; CHAIN_HASH_LEN], refused: 0 }),
        }
    }

    #[test]
    fn cut_exchange_golden_parses_and_rebuilds_byte_for_byte() {
        let body = cut_exchange_body();
        let bytes = read_hex("cut-exchange.hex");
        let parsed = Receipt::parse(&bytes).expect("cut golden verifies");
        let pair = keypair(1);
        assert_eq!(parsed.version, VERSION_V3);
        assert_eq!(parsed.body, body);
        assert_eq!(parsed.signer, pubkey_array(&pair));
        assert_eq!(parsed.encode(), bytes, "parse then encode is the input");
        let rebuilt = Receipt::build(&body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("encodable");
        assert_eq!(rebuilt.encode(), bytes, "rebuild from the spec's inputs");
        assert_eq!(rebuilt.chain_hash(), parsed.chain_hash());
    }

    #[test]
    fn a_v2_receipt_and_a_v3_receipt_chain_together() {
        let mut v2 = valid_body();
        v2.chain = Some(ChainFields { seq: 0, prev: [0u8; CHAIN_HASH_LEN], refused: 0 });
        let r2 = build_signed(&v2, 1);
        let mut v3 = cut_exchange_body();
        v3.chain = Some(ChainFields { seq: 1, prev: r2.chain_hash(), refused: 0 });
        let r3 = build_signed(&v3, 1);
        assert_eq!(r3.version, VERSION_V3);
        let report = verify_chain(&[r2, r3]);
        assert!(report.is_valid(), "{report:?}");
    }

    #[test]
    fn v3_parse_rejections_name_the_broken_rule() {
        // Split 1 with split-0 kinds, a misplaced or repeated system prompt, a response
        // block followed by a request part, an unknown kind, and no parts at all.
        for kinds in [&[1u64, 2][..], &[4, 3][..], &[3, 3][..], &[4, 7, 4][..], &[4, 8][..], &[][..]] {
            assert_eq!(Receipt::parse(&sign_raw_chained(1, kinds, 3)), Err(Error::BadPartKinds), "{kinds:?}");
        }
        // A v3 body with split 0 is a version/shape mismatch.
        assert_eq!(Receipt::parse(&sign_raw_chained(0, &[1, 2], 3)), Err(Error::UnexpectedField("body")));
        // Version 2 keeps its split-0 rule: split 1 there is still an unsupported split.
        assert_eq!(Receipt::parse(&sign_raw_chained(1, &[4, 7], 2)), Err(Error::UnsupportedSplit(1)));
        // And a valid split-1 shape parses under v3.
        assert!(Receipt::parse(&sign_raw_chained(1, &[3, 4, 7], 3)).is_ok());
    }

    #[test]
    fn chain_of_three_verifies() {
        let chain = chain_of_three([0, 0, 0], 1);
        assert!(chain.iter().all(|r| r.version == VERSION_V2));
        // Each receipt also parses back from its own bytes.
        for r in &chain {
            assert_eq!(Receipt::parse(&r.encode()), Ok(r.clone()));
        }
        let report = verify_chain(&chain);
        assert!(report.is_valid(), "{report:?}");
        assert_eq!(report.problems, vec![]);
        assert_eq!(report.gaps, vec![]);
        assert_eq!(report.total_refused, 0);
    }

    #[test]
    fn chain_verification_reports_a_dropped_receipt_as_missing() {
        let chain = chain_of_three([0, 0, 0], 1);
        let run = vec![chain[0].clone(), chain[2].clone()];
        let report = verify_chain(&run);
        assert!(!report.is_valid());
        assert!(report.problems.contains(&ChainProblem::MissingSeq { expected: 1, found: 2 }), "{report:?}");
        assert!(report.problems.contains(&ChainProblem::BrokenPrevLink { seq: 2 }), "{report:?}");
    }

    #[test]
    fn chain_verification_reports_swapped_receipts_as_out_of_order() {
        let chain = chain_of_three([0, 0, 0], 1);
        let run = vec![chain[0].clone(), chain[2].clone(), chain[1].clone()];
        let report = verify_chain(&run);
        assert!(!report.is_valid());
        assert!(report.problems.iter().any(|p| matches!(p, ChainProblem::OutOfOrderSeq { expected: 3, found: 1 })), "{report:?}");
    }

    #[test]
    fn chain_verification_reports_a_replayed_receipt_as_repeated() {
        let chain = chain_of_three([0, 0, 0], 1);
        let run = vec![chain[0].clone(), chain[1].clone(), chain[1].clone(), chain[2].clone()];
        let report = verify_chain(&run);
        assert!(!report.is_valid());
        assert!(report.problems.contains(&ChainProblem::RepeatedSeq { seq: 1 }), "{report:?}");
    }

    #[test]
    fn chain_verification_reports_a_refused_gap_without_invalidating() {
        let chain = chain_of_three([0, 0, 2], 1);
        let report = verify_chain(&chain);
        assert!(report.is_valid(), "{report:?}");
        assert_eq!(report.gaps, vec![ChainGap { after_seq: Some(1), seq: 2, refused: 2 }]);
        assert_eq!(report.total_refused, 2);
    }

    #[test]
    fn chain_verification_reports_a_mixed_signer() {
        let chain = chain_of_three([0, 0, 0], 1);
        let mut body = valid_body();
        body.chain = Some(ChainFields { seq: 2, prev: chain[1].chain_hash(), refused: 0 });
        let foreign = build_signed(&body, 2);
        let run = vec![chain[0].clone(), chain[1].clone(), foreign];
        let report = verify_chain(&run);
        assert!(!report.is_valid());
        assert!(report.problems.contains(&ChainProblem::MixedSigner { index: 2 }), "{report:?}");
    }

    #[test]
    fn chain_verification_reports_an_unchained_v1_receipt_in_a_run() {
        let chain = chain_of_three([0, 0, 0], 1);
        let v1 = build_signed(&valid_body(), 1);
        assert_eq!(v1.version, VERSION_V1);
        let run = vec![chain[0].clone(), v1];
        let report = verify_chain(&run);
        assert!(!report.is_valid());
        assert!(report.problems.contains(&ChainProblem::Unchained { index: 1 }), "{report:?}");
    }

    #[test]
    fn chain_verification_reports_a_wrong_genesis_prev() {
        let mut body = valid_body();
        body.chain = Some(ChainFields { seq: 0, prev: [9u8; CHAIN_HASH_LEN], refused: 0 });
        let report = verify_chain(&[build_signed(&body, 1)]);
        assert!(!report.is_valid());
        assert!(report.problems.contains(&ChainProblem::BrokenPrevLink { seq: 0 }), "{report:?}");
    }

    #[test]
    fn chain_window_starting_above_seq_zero_verifies_when_internally_linked() {
        let chain = chain_of_three([0, 0, 0], 1);
        let report = verify_chain(&chain[1..]);
        assert!(report.is_valid(), "{report:?}");
        assert_eq!(report.problems, vec![]);
    }

    #[test]
    fn flipping_any_byte_of_the_first_example_is_rejected() {
        let good = read_hex("complete-exchange.hex");
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x01;
            assert!(Receipt::parse(&bad).is_err(), "flipping a bit of byte {i} was accepted");
        }
        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(Receipt::parse(&trailing), Err(Error::TrailingBytes));
        assert!(Receipt::parse(&good[..good.len().saturating_sub(1)]).is_err());
        assert_eq!(Receipt::parse(&[]), Err(Error::Truncated));
    }

    #[test]
    fn non_shortest_head_is_rejected() {
        assert_eq!(Receipt::parse(&[0x18, 0x01]), Err(Error::NonShortestHead));
    }

    #[test]
    fn nesting_five_is_rejected() {
        assert_eq!(Receipt::parse(&[0x81, 0x81, 0x81, 0x81, 0x81, 0x80]), Err(Error::NestingTooDeep));
    }

    #[test]
    fn unordered_and_duplicate_map_keys_are_rejected() {
        assert_eq!(Receipt::parse(&[0xa2, 0x02, 0x00, 0x01, 0x00]), Err(Error::UnorderedMapKey));
        assert_eq!(Receipt::parse(&[0xa2, 0x01, 0x00, 0x01, 0x00]), Err(Error::DuplicateMapKey));
    }

    #[test]
    fn version_zero_and_unknown_versions_are_rejected() {
        assert_eq!(Receipt::parse(&sign_raw_body(&raw_good(), 0)), Err(Error::UnknownVersion(0)));
        assert_eq!(Receipt::parse(&sign_raw_body(&raw_good(), 4)), Err(Error::UnknownVersion(4)));
        assert_eq!(Receipt::parse(&sign_raw_body(&raw_good(), u64::MAX)), Err(Error::UnknownVersion(u64::MAX)));
        // Versions 2 and 3 are implemented, but their bodies must be exactly keys 1-6: a
        // v1-shaped body under a v2 or v3 envelope is rejected on its fields, not silently
        // read as v1.
        assert_eq!(Receipt::parse(&sign_raw_body(&raw_good(), 2)), Err(Error::UnexpectedField("body")));
        assert_eq!(Receipt::parse(&sign_raw_body(&raw_good(), 3)), Err(Error::UnexpectedField("body")));
    }

    #[test]
    fn bad_signature_fails_before_the_field_rules() {
        // A validly signed body with a bad method fails on the field rule...
        let raw = Raw { method: "post", ..raw_good() };
        let signed = sign_raw_body(&raw, 1);
        assert_eq!(Receipt::parse(&signed), Err(Error::BadMethod));
        // ...but the same body under a broken signature fails on the signature, first: the
        // body is never decoded, so its field rules are never reached. The last envelope
        // byte is the signature's.
        let mut bad = signed.clone();
        let last = bad.len().checked_sub(1).expect("non-empty");
        bad[last] ^= 0x01;
        assert_eq!(Receipt::parse(&bad), Err(Error::BadSignature));
        // And a valid body under a broken signature is BadSignature too.
        let mut bad2 = sign_raw_body(&raw_good(), 1);
        let last2 = bad2.len().checked_sub(1).expect("non-empty");
        bad2[last2] ^= 0x01;
        assert_eq!(Receipt::parse(&bad2), Err(Error::BadSignature));
    }

    #[test]
    fn split_other_than_zero_is_rejected() {
        let raw = Raw { split: 1, ..raw_good() };
        assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::UnsupportedSplit(1)));
    }

    #[test]
    fn kind_three_in_split_zero_is_rejected() {
        for kinds in [&[3u64, 2][..], &[1, 3][..], &[2, 1][..], &[1][..], &[1, 2, 3][..]] {
            let raw = Raw { kinds, ..raw_good() };
            assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::BadPartKinds), "{kinds:?}");
        }
    }

    #[test]
    fn signed_bodies_with_bad_fields_are_rejected() {
        let long_method = "A".repeat(MAX_METHOD_BYTES + 1);
        for method in ["", "post", "Post", "M-SEARCH", "GE T", long_method.as_str()] {
            let raw = Raw { method, ..raw_good() };
            assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::BadMethod), "{method:?}");
        }
        let longest_method = "A".repeat(MAX_METHOD_BYTES);
        let raw = Raw { method: &longest_method, ..raw_good() };
        assert!(Receipt::parse(&sign_raw_body(&raw, 1)).is_ok(), "a 16-byte method is in range");

        let long_path = format!("/{}", "a".repeat(MAX_PATH_BYTES));
        for path in ["", "*", "v1/messages", "/v1/messages?x=1", "/v1/messages#top", "/v1 /messages", long_path.as_str()] {
            let raw = Raw { path, ..raw_good() };
            assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::BadPath), "{path:?}");
        }
        let longest_path = format!("/{}", "a".repeat(MAX_PATH_BYTES - 1));
        let raw = Raw { path: &longest_path, ..raw_good() };
        assert!(Receipt::parse(&sign_raw_body(&raw, 1)).is_ok(), "a 2048-byte path is in range");

        for status in [0, 99, 600, 999] {
            let raw = Raw { status, ..raw_good() };
            assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::BadStatus), "{status}");
        }
        let raw = Raw { flags: 2, ..raw_good() };
        assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::BadFlags));
        let raw = Raw { extra_capture_field: true, ..raw_good() };
        assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::UnexpectedField("capture")));
        let raw = Raw { commitment_len: 31, ..raw_good() };
        assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::WrongLength("part commitment")));
    }

    #[test]
    fn too_many_parts_is_rejected_by_count_not_size() {
        let kinds = |n: usize| (0..n).map(|i| if i.is_multiple_of(2) { 1 } else { 2 }).collect::<Vec<u64>>();
        let at_limit = kinds(MAX_PARTS);
        let raw = Raw { kinds: &at_limit, ..raw_good() };
        assert_eq!(
            Receipt::parse(&sign_raw_body(&raw, 1)),
            Err(Error::BadPartKinds),
            "4096 parts is within the count limit, so it fails only on split 0 needing exactly two"
        );
        let over = kinds(MAX_PARTS + 1);
        let raw = Raw { kinds: &over, ..raw_good() };
        assert_eq!(Receipt::parse(&sign_raw_body(&raw, 1)), Err(Error::TooManyParts));
    }

    #[test]
    fn a_receipt_over_the_size_limit_is_rejected_for_its_size() {
        assert_eq!(Receipt::parse(&vec![0u8; MAX_RECEIPT_BYTES + 1]), Err(Error::TooLarge));
        // At the limit the size rule no longer applies: it fails later, on the encoding.
        assert_ne!(Receipt::parse(&vec![0u8; MAX_RECEIPT_BYTES]), Err(Error::TooLarge));
    }

    #[test]
    fn the_writer_refuses_a_body_the_verifier_would_reject() {
        // The writer applies the verifier's predicates before signing anything.
        let mut body = valid_body();
        body.capture.method = "post".into();
        assert_eq!(body.encode(), Err(Error::BadMethod));
        let mut body = valid_body();
        body.capture.path = "/v1/messages?key=secret".into();
        assert_eq!(body.encode(), Err(Error::BadPath));
        let mut body = valid_body();
        body.capture.status = 600;
        assert_eq!(body.encode(), Err(Error::BadStatus));
        let mut body = valid_body();
        body.capture.flags = 2;
        assert_eq!(body.encode(), Err(Error::BadFlags));
        let mut body = valid_body();
        body.split = 1;
        assert_eq!(body.encode(), Err(Error::UnsupportedSplit(1)));
        let mut body = valid_body();
        body.parts[1].kind = 3;
        assert_eq!(body.encode(), Err(Error::BadPartKinds));
        let mut body = valid_body();
        body.parts = vec![body.parts[0]; 4097];
        assert_eq!(body.encode(), Err(Error::TooManyParts));
        assert!(valid_body().encode().is_ok());
        // Split 1 needs chain fields and the Messages cut's kinds.
        let mut body = cut_exchange_body();
        assert!(body.encode().is_ok());
        body.parts[0].kind = PART_KIND_MESSAGE;
        body.parts[1].kind = PART_KIND_SYSTEM_PROMPT;
        assert_eq!(body.encode(), Err(Error::BadPartKinds));
        let mut body = cut_exchange_body();
        body.chain = None;
        assert_eq!(body.encode(), Err(Error::UnsupportedSplit(1)));
    }

    #[test]
    fn commitment_binds_kind_index_salt_and_content() {
        let salt = [0x11u8; SALT_LEN];
        let base = commitment(1, 0, &salt, b"request");
        assert_ne!(commitment(2, 0, &salt, b"request"), base, "kind is bound");
        assert_ne!(commitment(1, 1, &salt, b"request"), base, "index is bound");
        assert_ne!(commitment(1, 0, &[0x22u8; SALT_LEN], b"request"), base, "salt is bound");
        assert_ne!(commitment(1, 0, &salt, b"changed"), base, "content is bound");
        assert_eq!(commitment(1, 0, &salt, b"request"), base, "deterministic");
    }

    #[test]
    fn a_disclosed_part_checks_and_a_changed_one_does_not() {
        let exs = examples();
        let ex = &exs[0];
        let parsed = Receipt::parse(&read_hex(ex.file)).expect("worked example verifies");
        assert_eq!(parsed.check_disclosed(0, PART_KIND_REQUEST_BODY, &ex.salts[0], ex.request_body), Ok(()));
        assert_eq!(parsed.check_disclosed(1, PART_KIND_RESPONSE_BODY, &ex.salts[1], ex.response_body), Ok(()));
        assert_eq!(parsed.body.check_disclosed(0, PART_KIND_REQUEST_BODY, &ex.salts[0], ex.request_body), Ok(()));
        assert_eq!(check_disclosed(&parsed.body, 0, PART_KIND_REQUEST_BODY, &ex.salts[0], ex.request_body), Ok(()));
        assert_eq!(
            parsed.check_disclosed(0, PART_KIND_REQUEST_BODY, &ex.salts[0], b"changed"),
            Err(Error::CommitmentMismatch),
            "wrong content"
        );
        assert_eq!(
            parsed.check_disclosed(1, PART_KIND_RESPONSE_BODY, &ex.salts[0], ex.request_body),
            Err(Error::CommitmentMismatch),
            "wrong index: part 0's salt and content at part 1"
        );
        assert_eq!(
            parsed.check_disclosed(0, PART_KIND_RESPONSE_BODY, &ex.salts[0], ex.request_body),
            Err(Error::DisclosureKindMismatch),
            "wrong kind for the part at that index"
        );
        assert_eq!(
            parsed.check_disclosed(2, PART_KIND_REQUEST_BODY, &ex.salts[0], ex.request_body),
            Err(Error::DisclosureIndexOutOfRange(2))
        );
    }

    #[test]
    fn disclosed_content_over_the_limit_is_refused_before_hashing() {
        let parsed = Receipt::parse(&read_hex("complete-exchange.hex")).expect("verifies");
        let big = vec![0u8; MAX_CONTENT_BYTES + 1];
        assert_eq!(parsed.check_disclosed(0, PART_KIND_REQUEST_BODY, &[0x11u8; SALT_LEN], &big), Err(Error::ContentTooLarge));
    }

    /// The profile map `encode` writes, built by hand with a chosen key length, for the
    /// rejections only the parser can reach.
    fn notary_raw(host: &str, key_len: usize) -> Vec<u8> {
        let mut out = Vec::new();
        cbor::write_head(&mut out, cbor::MAP_BASE, 2);
        cbor::write_head(&mut out, cbor::UINT_BASE, 1);
        cbor::write_text(&mut out, host);
        cbor::write_head(&mut out, cbor::UINT_BASE, 2);
        cbor::write_bytes(&mut out, &vec![0u8; key_len]);
        out
    }

    #[test]
    fn a_notary_identity_round_trips_and_refuses_what_is_out_of_range() {
        let ok = NotaryIdentity { host: "mek.example".into(), public_key: [7u8; NOTARY_KEY_LEN] };
        let bytes = ok.encode().expect("valid");
        assert_eq!(bytes[0], 0xa2, "a map of two");
        assert_eq!(NotaryIdentity::parse(&bytes), Ok(ok.clone()));

        // The host rule: lowercase DNS labels, no normalization.
        let longest = format!("{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63));
        for good in ["mek.example", "127.0.0.1", "a", longest.as_str()] {
            assert_eq!(NotaryIdentity { host: good.into(), public_key: [7u8; NOTARY_KEY_LEN] }.validate(), Ok(()), "{good:?}");
        }
        let too_long = format!("{}.{}.{}.{}", "a".repeat(63), "b".repeat(63), "c".repeat(63), "d".repeat(63));
        assert!(too_long.len() > MAX_NOTARY_HOST_BYTES);
        for bad in [
            "",
            "MEK.example",
            "mek..example",
            "-mek.example",
            "mek-.example",
            "mek_example",
            "mek example",
            "mek.",
            too_long.as_str(),
            "mek/example",
        ] {
            assert_eq!(
                NotaryIdentity { host: bad.into(), public_key: [7u8; NOTARY_KEY_LEN] }.validate(),
                Err(Error::BadNotaryHost),
                "{bad:?}"
            );
            assert_eq!(NotaryIdentity::parse(&notary_raw(bad, NOTARY_KEY_LEN)), Err(Error::BadNotaryHost), "{bad:?}");
        }
        assert_eq!(NotaryIdentity { host: "mek.example".into(), public_key: [7u8; NOTARY_KEY_LEN] }.encode(), Ok(bytes.clone()));

        // The key is exactly 32 bytes.
        assert_eq!(NotaryIdentity::parse(&notary_raw("mek.example", NOTARY_KEY_LEN - 1)), Err(Error::WrongLength("notary public key")));
        assert_eq!(NotaryIdentity::parse(&notary_raw("mek.example", NOTARY_KEY_LEN + 1)), Err(Error::WrongLength("notary public key")));

        // Structure: exactly the two keys, in order, and nothing after the map.
        let mut extra = Vec::new();
        cbor::write_head(&mut extra, cbor::MAP_BASE, 3);
        for key in [1u64, 2, 3] {
            cbor::write_head(&mut extra, cbor::UINT_BASE, key);
            cbor::write_uint(&mut extra, 0);
        }
        assert_eq!(NotaryIdentity::parse(&extra), Err(Error::UnexpectedField("notary")));
        let mut missing = Vec::new();
        cbor::write_head(&mut missing, cbor::MAP_BASE, 1);
        cbor::write_head(&mut missing, cbor::UINT_BASE, 1);
        cbor::write_text(&mut missing, "mek.example");
        assert_eq!(NotaryIdentity::parse(&missing), Err(Error::UnexpectedField("notary")));
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(NotaryIdentity::parse(&trailing), Err(Error::TrailingBytes));
        assert_eq!(NotaryIdentity::parse(&[0xa0]), Err(Error::UnexpectedField("notary")));
        assert_eq!(NotaryIdentity::parse(&[0x61, 0x61]), Err(Error::WrongType("notary")));
        // A key written non-shortest: 1 as 0x18 0x01.
        let mut long_key = vec![0xa2, 0x18, 0x01];
        long_key.extend(notary_raw("mek.example", NOTARY_KEY_LEN).into_iter().skip(3));
        assert_eq!(NotaryIdentity::parse(&long_key), Err(Error::NonShortestHead));
    }

    /// Property tests (tear-pbt). A failure prints a `PBT_REPLAY=tpbt2_...` line that replays it.
    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;
        /// A host of the allowed alphabet (many invalid, by position), to exercise both answers.
        fn notary_host() -> Gen<String> {
            const ALPHABET: &[u8] = b"abz019.-";
            gens::vec(gens::u8_range(0..=8), 0..=20)
                .map(|bytes| bytes.iter().map(|b| char::from(*ALPHABET.get(usize::from(*b)).unwrap_or(&b'a'))).collect())
        }

        #[test]
        fn a_notary_identity_round_trips_when_valid() {
            property(gens::tuple((notary_host(), commitment32())), |_cx, (host, public_key): (String, [u8; COMMITMENT_LEN])| {
                let id = NotaryIdentity { host, public_key };
                if id.validate().is_ok() {
                    let bytes = id.encode().expect("a valid identity encodes");
                    prop_assert_eq!(NotaryIdentity::parse(&bytes), Ok(id));
                }
            })
            .check();
        }

        #[test]
        fn arbitrary_bytes_never_panic_the_notary_parser() {
            property(gens::bytes().min_len(0).max_len(512), |_cx, bytes: Vec<u8>| {
                if let Ok(id) = NotaryIdentity::parse(&bytes) {
                    let again = NotaryIdentity::parse(&id.encode().expect("a parsed identity is valid"));
                    prop_assert_eq!(again, Ok(id));
                }
            })
            .check();
        }

        fn method() -> Gen<String> {
            gens::vec(gens::u8_range(0..=25), 1..=16)
                .map(|letters| letters.iter().map(|b| char::from(b'A'.checked_add(*b).unwrap_or(b'A'))).collect::<String>())
        }

        fn path() -> Gen<String> {
            const ALPHABET: &[u8] = b"abcXYZ019-._~%/";
            gens::vec(gens::u8_range(0..=15), 0..=64).map(|idxs| {
                let mut out = String::from("/");
                for i in &idxs {
                    out.push(char::from(ALPHABET.get(usize::from(*i)).copied().unwrap_or(b'a')));
                }
                out
            })
        }

        fn commitment32() -> Gen<[u8; COMMITMENT_LEN]> {
            gens::bytes().min_len(COMMITMENT_LEN).max_len(COMMITMENT_LEN).map(|v: Vec<u8>| v.try_into().unwrap_or([0u8; COMMITMENT_LEN]))
        }

        fn chain_fields() -> Gen<Option<ChainFields>> {
            gens::tuple((gens::bool(), gens::u64_range(0..=u64::MAX), commitment32(), gens::u64_range(0..=u64::MAX)))
                .map(|(chained, seq, prev, refused)| if chained { Some(ChainFields { seq, prev, refused }) } else { None })
        }

        fn valid_bodies() -> Gen<Body> {
            // `gens::tuple` tops out at arity 8, so the two times and the chain fields each
            // travel as one nested tuple element.
            gens::tuple((
                method(),
                path(),
                gens::u64_range(STATUS_MIN..=STATUS_MAX),
                gens::tuple((gens::u64_range(0..=u64::MAX), gens::u64_range(0..=u64::MAX))),
                gens::bool(),
                commitment32(),
                commitment32(),
                chain_fields(),
            ))
            .map(|(method, path, status, (started_ns, elapsed_ns), truncated, first, second, chain)| Body {
                capture: Capture { method, path, status, started_ns, elapsed_ns, flags: u64::from(truncated) },
                split: SPLIT_WHOLE_BODIES,
                parts: vec![
                    Part { kind: PART_KIND_REQUEST_BODY, commitment: first },
                    Part { kind: PART_KIND_RESPONSE_BODY, commitment: second },
                ],
                chain,
            })
        }

        /// (a) Arbitrary bytes: parse never panics, and anything it accepts re-encodes to a
        /// receipt it accepts again, equal.
        #[test]
        fn arbitrary_bytes_never_panic_the_parser() {
            property(gens::bytes().min_len(0).max_len(2048), |_cx, bytes: Vec<u8>| {
                if let Ok(parsed) = Receipt::parse(&bytes) {
                    prop_assert_eq!(Receipt::parse(&parsed.encode()), Ok(parsed));
                }
            })
            .check();
        }

        /// (b) Arbitrary valid bodies: encode, sign, parse round-trips equal, and re-encoding
        /// is byte-identical.
        #[test]
        fn valid_bodies_round_trip_through_a_signed_receipt() {
            property(valid_bodies(), |_cx, body: Body| {
                let pair = keypair(7);
                let receipt = Receipt::build(&body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("a valid body builds");
                let encoded = body.encode().expect("valid body encodes");
                prop_assert_eq!(receipt.body_bytes(), encoded.as_slice());
                let bytes = receipt.encode();
                let parsed = Receipt::parse(&bytes).expect("our own receipt verifies");
                prop_assert_eq!(parsed, receipt);
                prop_assert_eq!(parsed.encode(), bytes);
            })
            .check();
        }

        /// A kind sequence obeying split 1's rules: optional kind 3 first, request kinds
        /// (4/5/6), then a suffix of kind 7s; never empty.
        fn v3_kinds(has_system: bool, choices: &[u8], responses: u8) -> Vec<u64> {
            let mut kinds: Vec<u64> = Vec::new();
            if has_system {
                kinds.push(PART_KIND_SYSTEM_PROMPT);
            }
            for choice in choices {
                kinds.push(match choice {
                    0 => PART_KIND_MESSAGE,
                    1 => PART_KIND_TOOL_CALL,
                    _ => PART_KIND_TOOL_RESULT,
                });
            }
            let responses = usize::from(responses);
            kinds.extend(std::iter::repeat_n(PART_KIND_RESPONSE_BLOCK, responses));
            if kinds.is_empty() {
                kinds.push(PART_KIND_MESSAGE);
            }
            kinds
        }

        fn valid_v3_bodies() -> Gen<Body> {
            // `gens::tuple` tops out at arity 8, so related fields travel as nested tuples.
            gens::tuple((
                method(),
                path(),
                gens::u64_range(STATUS_MIN..=STATUS_MAX),
                gens::tuple((gens::u64_range(0..=u64::MAX), gens::u64_range(0..=u64::MAX))),
                gens::tuple((gens::bool(), gens::bool())),
                gens::tuple((gens::vec(gens::u8_range(0..=2), 0..=8), gens::u8_range(0..=8))),
                gens::vec(commitment32(), 0..=16),
                gens::tuple((gens::u64_range(0..=u64::MAX), commitment32(), gens::u64_range(0..=u64::MAX))),
            ))
            .map(
                |(
                    method,
                    path,
                    status,
                    (started_ns, elapsed_ns),
                    (truncated, has_system),
                    (choices, responses),
                    commitments,
                    (seq, prev, refused),
                )| {
                    let kinds = v3_kinds(has_system, &choices, responses);
                    let parts = kinds
                        .iter()
                        .enumerate()
                        .map(|(i, kind)| Part { kind: *kind, commitment: commitments.get(i).copied().unwrap_or([0u8; COMMITMENT_LEN]) })
                        .collect();
                    Body {
                        capture: Capture { method, path, status, started_ns, elapsed_ns, flags: u64::from(truncated) },
                        split: SPLIT_MESSAGES,
                        parts,
                        chain: Some(ChainFields { seq, prev, refused }),
                    }
                },
            )
        }

        /// (b2) Arbitrary valid v3 bodies: encode, sign, parse round-trips equal.
        #[test]
        fn valid_v3_bodies_round_trip_through_a_signed_receipt() {
            property(valid_v3_bodies(), |_cx, body: Body| {
                let pair = keypair(7);
                let receipt = Receipt::build(&body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("a valid v3 body builds");
                prop_assert_eq!(receipt.version, VERSION_V3);
                let bytes = receipt.encode();
                let parsed = Receipt::parse(&bytes).expect("our own v3 receipt verifies");
                prop_assert_eq!(parsed, receipt);
                prop_assert_eq!(parsed.encode(), bytes);
            })
            .check();
        }

        /// (c) Mutations of a valid receipt — byte flips and truncations: parse never panics.
        #[test]
        fn mutations_of_a_valid_receipt_never_panic_the_parser() {
            property(
                (gens::usize_range(0..=usize::MAX), gens::u8_range(1..=255), gens::bool()),
                |_cx, (at, delta, truncate): (usize, u8, bool)| {
                    let pair = keypair(9);
                    let body = valid_body();
                    let receipt = Receipt::build(&body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("valid body builds");
                    let bytes = receipt.encode();
                    if truncate {
                        let keep = at % bytes.len().checked_add(1).unwrap_or(bytes.len());
                        let _ = Receipt::parse(&bytes[..keep]);
                    } else {
                        let mut bad = bytes.clone();
                        let i = at % bad.len();
                        bad[i] = bad[i].wrapping_add(delta);
                        let _ = Receipt::parse(&bad);
                    }
                },
            )
            .check();
        }

        /// (d) Arbitrary runs of valid bodies (mixed v1/v2, mixed signers, arbitrary seqs):
        /// `verify_chain` never panics, validity is exactly "no problems", and the gap total
        /// is the saturating sum of the chained receipts' `refused` fields.
        #[test]
        fn verify_chain_never_panics_on_arbitrary_receipt_slices() {
            property(gens::vec(valid_bodies(), 0..=8), |_cx, bodies: Vec<Body>| {
                let receipts: Vec<Receipt> = bodies
                    .iter()
                    .enumerate()
                    .map(|(i, body)| {
                        let seed = if i.is_multiple_of(2) { 7 } else { 8 };
                        let pair = keypair(seed);
                        Receipt::build(body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("a valid body builds")
                    })
                    .collect();
                let report = verify_chain(&receipts);
                prop_assert_eq!(report.is_valid(), report.problems.is_empty());
                let expected_total = receipts.iter().fold(0u64, |acc, r| match &r.body.chain {
                    Some(chain) => acc.saturating_add(chain.refused),
                    None => acc,
                });
                prop_assert_eq!(report.total_refused, expected_total);
                prop_assert!(report.gaps.iter().all(|gap| gap.refused > 0));
                let gap_total = report.gaps.iter().fold(0u64, |acc, gap| acc.saturating_add(gap.refused));
                prop_assert_eq!(gap_total, expected_total);
            })
            .check();
        }

        #[derive(Clone, Debug)]
        struct Secret {
            salt: [u8; SALT_LEN],
            content: Vec<u8>,
        }

        #[derive(Clone, Debug)]
        struct Disclosed {
            body: Body,
            secrets: Vec<Secret>,
        }

        fn salt32() -> Gen<[u8; SALT_LEN]> {
            gens::bytes().min_len(SALT_LEN).max_len(SALT_LEN).map(|v: Vec<u8>| v.try_into().unwrap_or([0u8; SALT_LEN]))
        }

        fn secret() -> Gen<Secret> {
            gens::tuple((salt32(), gens::bytes().min_len(0).max_len(64))).map(|(salt, content)| Secret { salt, content })
        }

        fn disclosed_whole_bodies() -> Gen<Disclosed> {
            gens::tuple((
                method(),
                path(),
                gens::u64_range(STATUS_MIN..=STATUS_MAX),
                gens::tuple((gens::u64_range(0..=u64::MAX), gens::u64_range(0..=u64::MAX))),
                gens::bool(),
                gens::tuple((secret(), secret())),
                chain_fields(),
            ))
            .map(|(method, path, status, (started_ns, elapsed_ns), truncated, (first, second), chain)| {
                let secrets = vec![first, second];
                let kinds = [PART_KIND_REQUEST_BODY, PART_KIND_RESPONSE_BODY];
                let parts = kinds
                    .iter()
                    .zip(secrets.iter())
                    .enumerate()
                    .map(|(i, (kind, secret))| Part {
                        kind: *kind,
                        commitment: commitment(*kind, u64::try_from(i).unwrap_or(u64::MAX), &secret.salt, &secret.content),
                    })
                    .collect();
                Disclosed {
                    body: Body {
                        capture: Capture { method, path, status, started_ns, elapsed_ns, flags: u64::from(truncated) },
                        split: SPLIT_WHOLE_BODIES,
                        parts,
                        chain,
                    },
                    secrets,
                }
            })
        }

        fn disclosed_v2_bodies() -> Gen<Disclosed> {
            disclosed_whole_bodies().map(|mut disclosed| {
                if disclosed.body.chain.is_none() {
                    disclosed.body.chain = Some(ChainFields { seq: 0, prev: [0u8; CHAIN_HASH_LEN], refused: 0 });
                }
                disclosed
            })
        }

        fn disclosed_v3_bodies() -> Gen<Disclosed> {
            gens::tuple((
                method(),
                path(),
                gens::u64_range(STATUS_MIN..=STATUS_MAX),
                gens::tuple((gens::u64_range(0..=u64::MAX), gens::u64_range(0..=u64::MAX))),
                gens::tuple((gens::bool(), gens::bool())),
                gens::tuple((gens::vec(gens::u8_range(0..=2), 0..=8), gens::u8_range(0..=8))),
                gens::vec(secret(), 0..=16),
                gens::tuple((gens::u64_range(0..=u64::MAX), commitment32(), gens::u64_range(0..=u64::MAX))),
            ))
            .map(
                |(
                    method,
                    path,
                    status,
                    (started_ns, elapsed_ns),
                    (truncated, has_system),
                    (choices, responses),
                    raw_secrets,
                    (seq, prev, refused),
                )| {
                    let kinds = v3_kinds(has_system, &choices, responses);
                    let mut secrets = Vec::with_capacity(kinds.len());
                    let mut parts = Vec::with_capacity(kinds.len());
                    for (i, kind) in kinds.iter().enumerate() {
                        let index = u64::try_from(i).unwrap_or(u64::MAX);
                        let fallback =
                            || Secret { salt: [u8::try_from(i).unwrap_or(0); SALT_LEN], content: vec![u8::try_from(i).unwrap_or(0)] };
                        let secret = raw_secrets.get(i).cloned().unwrap_or_else(fallback);
                        parts.push(Part { kind: *kind, commitment: commitment(*kind, index, &secret.salt, &secret.content) });
                        secrets.push(secret);
                    }
                    Disclosed {
                        body: Body {
                            capture: Capture { method, path, status, started_ns, elapsed_ns, flags: u64::from(truncated) },
                            split: SPLIT_MESSAGES,
                            parts,
                            chain: Some(ChainFields { seq, prev, refused }),
                        },
                        secrets,
                    }
                },
            )
        }

        fn any_disclosed_bodies() -> Gen<Disclosed> {
            gens::tuple((gens::bool(), disclosed_whole_bodies(), disclosed_v3_bodies()))
                .map(|(v3, whole, cut)| if v3 { cut } else { whole })
        }

        fn disclosed_chained_bodies() -> Gen<Disclosed> {
            gens::tuple((gens::bool(), disclosed_v2_bodies(), disclosed_v3_bodies())).map(|(v3, whole, cut)| if v3 { cut } else { whole })
        }

        fn build_disclosed(disclosed: &Disclosed, seed: u8) -> Receipt {
            build_signed(&disclosed.body, seed)
        }

        fn changed_content(content: &[u8]) -> Vec<u8> {
            let mut changed = content.to_vec();
            if let Some(first) = changed.first_mut() {
                *first ^= 1;
            } else {
                changed.push(1);
            }
            changed
        }

        fn changed_salt(salt: &[u8; SALT_LEN]) -> [u8; SALT_LEN] {
            let mut changed = *salt;
            changed[0] ^= 1;
            changed
        }

        /// (#19 replace) For arbitrary valid receipts with real disclosures, disclosing a part
        /// with changed content, a changed salt under the same kind and index, or a changed kind
        /// fails rule 8.
        #[test]
        fn replace_content_salt_and_kind_fail_verification() {
            property((any_disclosed_bodies(), gens::usize_range(0..=usize::MAX)), |_cx, (disclosed, at): (Disclosed, usize)| {
                let receipt = build_disclosed(&disclosed, 13);
                let parsed = Receipt::parse(&receipt.encode()).expect("valid disclosed receipt verifies");
                let count = parsed.body.parts.len();
                prop_assert!(count > 0);
                let index = at % count;
                let part = parsed.body.parts.get(index).expect("in range");
                let secret = disclosed.secrets.get(index).expect("one secret per part");
                prop_assert_eq!(
                    parsed.check_disclosed(index, part.kind, &secret.salt, &secret.content),
                    Ok(()),
                    "the honest disclosure verifies"
                );
                let bad_content = changed_content(&secret.content);
                prop_assert_ne!(bad_content, secret.content);
                prop_assert_eq!(
                    parsed.check_disclosed(index, part.kind, &secret.salt, &bad_content),
                    Err(Error::CommitmentMismatch),
                    "changed content"
                );
                let bad_salt = changed_salt(&secret.salt);
                prop_assert_ne!(bad_salt, secret.salt);
                prop_assert_eq!(
                    parsed.check_disclosed(index, part.kind, &bad_salt, &secret.content),
                    Err(Error::CommitmentMismatch),
                    "changed salt"
                );
                let other_kind = if part.kind == PART_KIND_REQUEST_BODY { PART_KIND_RESPONSE_BODY } else { PART_KIND_REQUEST_BODY };
                prop_assert_ne!(other_kind, part.kind);
                prop_assert_eq!(
                    parsed.check_disclosed(index, other_kind, &secret.salt, &secret.content),
                    Err(Error::DisclosureKindMismatch),
                    "changed kind"
                );
            })
            .check();
        }

        /// (#19 reorder) Moving a disclosure to another index, swapping two parts' disclosures
        /// in either direction, and disclosing an out-of-range index all fail rule 8.
        #[test]
        fn reorder_moved_and_swapped_disclosures_fail_verification() {
            property(
                (any_disclosed_bodies(), gens::usize_range(0..=usize::MAX), gens::usize_range(0..=usize::MAX)),
                |_cx, (disclosed, at, bt): (Disclosed, usize, usize)| {
                    let receipt = build_disclosed(&disclosed, 14);
                    let parsed = Receipt::parse(&receipt.encode()).expect("valid disclosed receipt verifies");
                    let count = parsed.body.parts.len();
                    prop_assert!(count > 0);
                    let first_part = parsed.body.parts.first().expect("non-empty");
                    let first_secret = disclosed.secrets.first().expect("one secret per part");
                    prop_assert_eq!(
                        parsed.check_disclosed(count, first_part.kind, &first_secret.salt, &first_secret.content),
                        Err(Error::DisclosureIndexOutOfRange(count)),
                        "out-of-range index"
                    );
                    if count < 2 {
                        return;
                    }
                    let i = at % count;
                    let offset = bt % count.saturating_sub(1);
                    let j = i.wrapping_add(offset).wrapping_add(1) % count;
                    prop_assert_ne!(i, j);
                    let part_i = parsed.body.parts.get(i).expect("in range");
                    let part_j = parsed.body.parts.get(j).expect("in range");
                    let secret_i = disclosed.secrets.get(i).expect("one secret per part");
                    let secret_j = disclosed.secrets.get(j).expect("one secret per part");
                    prop_assert_eq!(
                        parsed.check_disclosed(j, part_j.kind, &secret_i.salt, &secret_i.content),
                        Err(Error::CommitmentMismatch),
                        "moving part {i}'s disclosure to index {j}"
                    );
                    prop_assert_eq!(
                        parsed.check_disclosed(i, part_i.kind, &secret_j.salt, &secret_j.content),
                        Err(Error::CommitmentMismatch),
                        "moving part {j}'s disclosure to index {i}"
                    );
                },
            )
            .check();
        }

        /// (#19 reorder) Two parts with identical content and distinct salts still cannot have
        /// their disclosures swapped or re-salted.
        #[test]
        fn swapping_disclosures_of_identical_content_parts_fails() {
            property(
                gens::tuple((salt32(), salt32(), gens::bytes().min_len(0).max_len(64))),
                |_cx, (salt_a, mut salt_b, content): ([u8; SALT_LEN], [u8; SALT_LEN], Vec<u8>)| {
                    if salt_b == salt_a {
                        salt_b[0] ^= 1;
                    }
                    prop_assert_ne!(salt_a, salt_b);
                    let secrets = vec![Secret { salt: salt_a, content: content.clone() }, Secret { salt: salt_b, content }];
                    let parts = secrets
                        .iter()
                        .enumerate()
                        .map(|(i, secret)| Part {
                            kind: PART_KIND_MESSAGE,
                            commitment: commitment(PART_KIND_MESSAGE, u64::try_from(i).unwrap_or(u64::MAX), &secret.salt, &secret.content),
                        })
                        .collect();
                    let disclosed = Disclosed {
                        body: Body {
                            capture: Capture {
                                method: "POST".into(),
                                path: "/v1/messages".into(),
                                status: 200,
                                started_ns: 0,
                                elapsed_ns: 0,
                                flags: 0,
                            },
                            split: SPLIT_MESSAGES,
                            parts,
                            chain: Some(ChainFields { seq: 0, prev: [0u8; CHAIN_HASH_LEN], refused: 0 }),
                        },
                        secrets,
                    };
                    let receipt = build_disclosed(&disclosed, 15);
                    let parsed = Receipt::parse(&receipt.encode()).expect("valid v3 receipt verifies");
                    let first = disclosed.secrets.first().expect("part 0");
                    let second = disclosed.secrets.get(1).expect("part 1");
                    prop_assert_eq!(&first.content, &second.content);
                    prop_assert_eq!(parsed.check_disclosed(0, PART_KIND_MESSAGE, &first.salt, &first.content), Ok(()));
                    prop_assert_eq!(parsed.check_disclosed(1, PART_KIND_MESSAGE, &second.salt, &second.content), Ok(()));
                    prop_assert_eq!(
                        parsed.check_disclosed(0, PART_KIND_MESSAGE, &second.salt, &first.content),
                        Err(Error::CommitmentMismatch),
                        "swapped salt under identical content at index 0"
                    );
                    prop_assert_eq!(
                        parsed.check_disclosed(1, PART_KIND_MESSAGE, &first.salt, &second.content),
                        Err(Error::CommitmentMismatch),
                        "swapped salt under identical content at index 1"
                    );
                },
            )
            .check();
        }

        /// (#19 hide) Omitting a disclosure leaves the receipt itself verifying, but a later
        /// fabricated content or salt claim for the hidden index fails rule 8.
        #[test]
        fn hide_omitted_disclosure_parses_but_a_fabricated_claim_fails() {
            property((disclosed_chained_bodies(), gens::usize_range(0..=usize::MAX)), |_cx, (disclosed, at): (Disclosed, usize)| {
                let receipt = build_disclosed(&disclosed, 16);
                let parsed = Receipt::parse(&receipt.encode()).expect("omitting every disclosure still parses");
                prop_assert_eq!(&parsed, &receipt);
                let count = parsed.body.parts.len();
                prop_assert!(count > 0);
                let hidden = at % count;
                let hidden_part = parsed.body.parts.get(hidden).expect("in range");
                let hidden_secret = disclosed.secrets.get(hidden).expect("one secret per part");
                for (i, (part, secret)) in parsed.body.parts.iter().zip(disclosed.secrets.iter()).enumerate() {
                    if i == hidden {
                        continue;
                    }
                    prop_assert_eq!(parsed.check_disclosed(i, part.kind, &secret.salt, &secret.content), Ok(()));
                }
                let fake_salt = changed_salt(&hidden_secret.salt);
                let fake_content = changed_content(&hidden_secret.content);
                prop_assert_eq!(
                    parsed.check_disclosed(hidden, hidden_part.kind, &fake_salt, &hidden_secret.content),
                    Err(Error::CommitmentMismatch),
                    "fabricated salt for hidden part"
                );
                prop_assert_eq!(
                    parsed.check_disclosed(hidden, hidden_part.kind, &hidden_secret.salt, &fake_content),
                    Err(Error::CommitmentMismatch),
                    "fabricated content for hidden part"
                );
                prop_assert_eq!(
                    parsed.check_disclosed(hidden, hidden_part.kind, &fake_salt, &fake_content),
                    Err(Error::CommitmentMismatch),
                    "fabricated salt and content for hidden part"
                );
            })
            .check();
        }

        /// (#19 hide) A body edited after signing (part removed, replaced or reordered) under
        /// the old envelope signature fails parse, for v2 whole-body and v3 cut receipts.
        #[test]
        fn hide_edited_body_with_reused_signature_fails_parse() {
            property(disclosed_chained_bodies(), |_cx, disclosed: Disclosed| {
                let receipt = build_disclosed(&disclosed, 17);
                let original_bytes = receipt.body_bytes().to_vec();
                let mut attempts: Vec<(&str, Body)> = Vec::new();
                let mut removed = receipt.body.clone();
                removed.parts.pop();
                attempts.push(("removed", removed));
                let mut replaced = receipt.body.clone();
                if let Some(part) = replaced.parts.first_mut() {
                    part.commitment[0] ^= 1;
                }
                attempts.push(("replaced", replaced));
                if let Some(pos) = receipt.body.parts.len().checked_sub(2) {
                    let mut reordered = receipt.body.clone();
                    if let Some(next) = pos.checked_add(1) {
                        reordered.parts.swap(pos, next);
                    }
                    attempts.push(("reordered", reordered));
                }
                for (what, body) in attempts {
                    let edited_bytes = encode_body_unchecked(&body);
                    if what == "reordered" && edited_bytes == original_bytes {
                        continue;
                    }
                    prop_assert_ne!(edited_bytes, original_bytes, "{what} body bytes changed");
                    let forged = envelope(receipt.version, &edited_bytes, &receipt.signer, &receipt.signature);
                    prop_assert_eq!(Receipt::parse(&forged), Err(Error::BadSignature), "{what}");
                }
            })
            .check();
        }

        /// (#19 hide) In a two-receipt chain, a redacted copy of the first receipt (body edited,
        /// old signature) fails parse and breaks the chain link to the second.
        #[test]
        fn redacted_copy_breaks_chain_link() {
            property(gens::tuple((disclosed_v2_bodies(), disclosed_v3_bodies())), |_cx, (v2, v3): (Disclosed, Disclosed)| {
                for (first_disclosed, second_disclosed) in [(v2.clone(), v3.clone()), (v3, v2)] {
                    let mut first_body = first_disclosed.body.clone();
                    first_body.chain = Some(ChainFields { seq: 0, prev: [0u8; CHAIN_HASH_LEN], refused: 0 });
                    let first = build_signed(&first_body, 18);
                    let mut second_body = second_disclosed.body.clone();
                    second_body.chain = Some(ChainFields { seq: 1, prev: first.chain_hash(), refused: 0 });
                    let second = build_signed(&second_body, 18);
                    prop_assert_eq!(Receipt::parse(&first.encode()), Ok(first.clone()));
                    prop_assert_eq!(Receipt::parse(&second.encode()), Ok(second.clone()));
                    prop_assert!(verify_chain(&[first.clone(), second.clone()]).is_valid());
                    let mut edited_body = first.body.clone();
                    edited_body.parts.pop();
                    let edited_bytes = encode_body_unchecked(&edited_body);
                    prop_assert_ne!(edited_bytes.as_slice(), first.body_bytes());
                    let edited = Receipt {
                        version: first.version,
                        body: edited_body,
                        signer: first.signer,
                        signature: first.signature,
                        body_bytes: edited_bytes,
                    };
                    prop_assert_eq!(Receipt::parse(&edited.encode()), Err(Error::BadSignature));
                    let report = verify_chain(&[edited, second]);
                    prop_assert!(!report.is_valid());
                    prop_assert!(report.problems.contains(&ChainProblem::BrokenPrevLink { seq: 1 }), "{report:?}");
                }
            })
            .check();
        }

        /// (#19 / #26) For arbitrary valid v1, v2 and v3 receipts (including non-empty chain
        /// fields), flipping any single bit at any byte index makes parse fail.
        #[test]
        fn any_single_bit_change_fails_parse() {
            property(
                (gens::bool(), valid_bodies(), valid_v3_bodies(), gens::usize_range(0..=usize::MAX), gens::u8_range(0..=7)),
                |_cx, (use_v3, mut whole, mut cut, at, bit): (bool, Body, Body, usize, u8)| {
                    let body = if use_v3 { &mut cut } else { &mut whole };
                    let pair = keypair(19);
                    let receipt = Receipt::build(body, pubkey_array(&pair), |m| sig_array(&pair, m)).expect("valid body builds");
                    let bytes = receipt.encode();
                    prop_assert!(Receipt::parse(&bytes).is_ok());
                    let index = at % bytes.len();
                    let mut bad = bytes.clone();
                    let mask = 1u8.wrapping_shl(u32::from(bit));
                    prop_assert_ne!(mask, 0);
                    bad[index] ^= mask;
                    prop_assert!(Receipt::parse(&bad).is_err(), "flipping bit {bit} of byte {index} was accepted");
                },
            )
            .check();
        }
    }

    /// The TLA+ model's declarative chain statements mirrored over real receipts
    /// (`docs/verification/ReceiptProtocol.tla`, `docs/verification.md`).
    ///
    /// Each mirror cites the definition it follows. One concretization is necessary: the
    /// model's `ChainHash(r) == <<r.signer, r.body.chain.seq>>` is an identity that stands for
    /// the code's SHA-256 link, justified by the assumed collision resistance of SHA-256
    /// (verification.md, Assumed). So [`is_chain`] checks the real link,
    /// `next.body.chain.prev == previous.chain_hash()`, where the model checks
    /// `rn[i + 1].body.chain.prev = ChainHash(rn[i])`.
    mod model {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        /// One planned receipt of [`arbitrary_runs`].
        #[derive(Clone, Debug)]
        struct Planned {
            chained: bool,
            messages: bool,
            seq: u64,
            refused: u64,
            prev_kind: u8,
            arbitrary_prev: [u8; CHAIN_HASH_LEN],
            second_signer: bool,
        }

        /// A 32-byte value no receipt of the run produced, for a `prev` that links nowhere.
        fn any_prev() -> Gen<[u8; CHAIN_HASH_LEN]> {
            gens::bytes()
                .min_len(CHAIN_HASH_LEN)
                .max_len(CHAIN_HASH_LEN)
                .map(|bytes: Vec<u8>| bytes.try_into().unwrap_or([0u8; CHAIN_HASH_LEN]))
        }

        /// One planned receipt: v1 (unchained) or v2/v3 (chained), either signer, with a
        /// `prev` that is the previous receipt's real link, the genesis zeros, or garbage.
        fn planned() -> Gen<Planned> {
            gens::tuple((
                gens::bool(),
                gens::bool(),
                gens::u64_range(0..=3),
                gens::u64_range(0..=3),
                gens::u8_range(0..=2),
                any_prev(),
                gens::bool(),
            ))
            .map(|(chained, messages, seq, refused, prev_kind, arbitrary_prev, second_signer)| Planned {
                chained,
                messages,
                seq,
                refused,
                prev_kind,
                arbitrary_prev,
                second_signer,
            })
        }

        /// Arbitrary runs of real signed receipts in generated order: 0 to 5 receipts, each
        /// v1 or chained (seq 0..=3, refused 0..=3), so duplicates and reorders arise from
        /// the independent choices, as the model's run over its receipt pool.
        fn arbitrary_runs() -> Gen<Vec<Receipt>> {
            gens::vec(planned(), 0..=5).map(|steps| {
                let mut run: Vec<Receipt> = Vec::new();
                for step in steps {
                    let mut body = if step.chained && step.messages { cut_exchange_body() } else { valid_body() };
                    if step.chained {
                        let prev = match step.prev_kind {
                            0 => run.last().map_or([0u8; CHAIN_HASH_LEN], Receipt::chain_hash),
                            1 => [0u8; CHAIN_HASH_LEN],
                            _ => step.arbitrary_prev,
                        };
                        body.chain = Some(ChainFields { seq: step.seq, prev, refused: step.refused });
                    }
                    let seed = if step.second_signer { 2 } else { 1 };
                    run.push(build_signed(&body, seed));
                }
                run
            })
        }

        /// `IsChain(rn)` (ReceiptProtocol.tla line 529): every receipt chained, all the same
        /// signer, `seq + 1` each step, each `prev` the previous link, and a first receipt at
        /// seq 0 linking to genesis (a window's first `prev` is unchecked).
        fn is_chain(run: &[Receipt]) -> bool {
            let Some(first) = run.first() else {
                return true;
            };
            if !run.iter().all(|receipt| receipt.signer == first.signer) {
                return false;
            }
            if !run.iter().all(|receipt| receipt.body.chain.is_some()) {
                return false;
            }
            for pair in run.windows(2) {
                let [previous, next] = pair else {
                    continue;
                };
                let (Some(previous_chain), Some(next_chain)) = (&previous.body.chain, &next.body.chain) else {
                    return false;
                };
                if previous_chain.seq.checked_add(1) != Some(next_chain.seq) {
                    return false;
                }
                if next_chain.prev != previous.chain_hash() {
                    return false;
                }
            }
            let Some(first_chain) = &first.body.chain else {
                return false;
            };
            first_chain.seq != 0 || first_chain.prev == [0u8; CHAIN_HASH_LEN]
        }

        /// `DeclarativeGaps(rn)` (line 595): over the chained subsequence, one entry per
        /// receipt with `refused > 0`, after the previous chained seq (`None` before genesis,
        /// `seq - 1` for a window's first).
        fn declarative_gaps(run: &[Receipt]) -> Vec<ChainGap> {
            let mut gaps = Vec::new();
            let mut previous_seq: Option<u64> = None;
            for receipt in run {
                let Some(chain) = &receipt.body.chain else {
                    continue;
                };
                if chain.refused > 0 {
                    let after_seq = previous_seq.or_else(|| chain.seq.checked_sub(1));
                    gaps.push(ChainGap { after_seq, seq: chain.seq, refused: chain.refused });
                }
                previous_seq = Some(chain.seq);
            }
            gaps
        }

        /// `DeclarativeTotal(rn)` (line 601): the chained receipts' refused sum, saturating
        /// as the Rust report does (the model sums exact integers).
        fn declarative_total(run: &[Receipt]) -> u64 {
            run.iter().filter_map(|receipt| receipt.body.chain.as_ref()).map(|chain| chain.refused).fold(0, u64::saturating_add)
        }

        /// A chain of real receipts: one signer, contiguous seq from `start` (0: genesis;
        /// above 0: a window), each `prev` the previous link, arbitrary refused counts.
        fn honest_run(start: u64, steps: Vec<(bool, u64)>) -> Vec<Receipt> {
            let mut run: Vec<Receipt> = Vec::new();
            let mut seq = start;
            let mut prev = [0u8; CHAIN_HASH_LEN];
            for (messages, refused) in steps {
                let mut body = if messages { cut_exchange_body() } else { valid_body() };
                body.chain = Some(ChainFields { seq, prev, refused });
                let receipt = build_signed(&body, 1);
                prev = receipt.chain_hash();
                seq = seq.checked_add(1).unwrap_or(seq);
                run.push(receipt);
            }
            run
        }

        /// Honest chains of one to five receipts, from genesis or a window start.
        fn honest_chains() -> Gen<Vec<Receipt>> {
            gens::tuple((gens::u64_range(0..=3), gens::vec(gens::tuple((gens::bool(), gens::u64_range(0..=3))), 1..=5)))
                .map(|(start, steps)| honest_run(start, steps))
        }

        /// A way to attack an honest chain, as the model's attacker does: drop a receipt,
        /// duplicate one, or reorder two.
        #[derive(Clone, Copy, Debug)]
        enum Mutation {
            Drop(usize),
            Duplicate(usize),
            Swap(usize, usize),
        }

        /// A generated honest chain of at least three and one mutation of it. A drop is an
        /// interior receipt: dropping the first leaves a window and dropping the last a
        /// prefix, both legitimately chains (`IsChain` accepts them), so they are no attack.
        fn mutated_chains() -> Gen<(Vec<Receipt>, Mutation)> {
            gens::tuple((
                gens::vec(gens::tuple((gens::bool(), gens::u64_range(0..=3))), 3..=5),
                gens::usize_range(0..=usize::MAX),
                gens::usize_range(0..=usize::MAX),
                gens::u8_range(0..=2),
            ))
            .map(|(steps, at, other, kind)| {
                let run = honest_run(0, steps);
                let len = run.len();
                let interior = len.saturating_sub(2);
                let mutation = match kind {
                    0 => Mutation::Drop(at.checked_rem(interior).unwrap_or(0).saturating_add(1)),
                    1 => Mutation::Duplicate(at.checked_rem(len).unwrap_or(0)),
                    _ => {
                        let first = at.checked_rem(len).unwrap_or(0);
                        let offset = other.checked_rem(len.saturating_sub(1)).unwrap_or(0);
                        let second = first.wrapping_add(offset).wrapping_add(1).checked_rem(len).unwrap_or(0);
                        Mutation::Swap(first, second)
                    }
                };
                (run, mutation)
            })
        }

        /// Applies a mutation to a run.
        fn mutated(run: &[Receipt], mutation: Mutation) -> Vec<Receipt> {
            let mut out = run.to_vec();
            match mutation {
                Mutation::Drop(index) => {
                    if index < out.len() {
                        out.remove(index);
                    }
                }
                Mutation::Duplicate(index) => {
                    if let Some(receipt) = out.get(index).cloned() {
                        out.insert(index, receipt);
                    }
                }
                Mutation::Swap(first, second) => {
                    if first < out.len() && second < out.len() {
                        out.swap(first, second);
                    }
                }
            }
            out
        }

        /// `ChainMatchesDeclarative` (line 795), over real receipts and the real hash: the
        /// report accepts exactly the runs the declarative `IsChain` accepts.
        #[test]
        fn chain_matches_declarative() {
            property(arbitrary_runs(), |_cx, run: Vec<Receipt>| {
                let report = verify_chain(&run);
                prop_assert_eq!(report.is_valid(), is_chain(&run));
                prop_assert_eq!(report.problems.is_empty(), is_chain(&run));
            })
            .check();
        }

        /// `ChainGapsAreRecorded` (line 800): the report's gaps and total are the declarative
        /// ones.
        #[test]
        fn chain_gaps_are_recorded() {
            property(arbitrary_runs(), |_cx, run: Vec<Receipt>| {
                let report = verify_chain(&run);
                prop_assert_eq!(report.gaps, declarative_gaps(&run));
                prop_assert_eq!(report.total_refused, declarative_total(&run));
            })
            .check();
        }

        /// The other direction of `ChainMatchesDeclarative`: an honest chain is accepted, so
        /// the two sides cannot both be vacuously false.
        #[test]
        fn honest_runs_are_chains() {
            property(honest_chains(), |_cx, run: Vec<Receipt>| {
                prop_assert!(!run.is_empty());
                prop_assert!(is_chain(&run));
                let report = verify_chain(&run);
                prop_assert!(report.is_valid(), "{report:?}");
                prop_assert!(report.problems.is_empty());
            })
            .check();
        }

        /// The attacker half of `ChainMatchesDeclarative`: a dropped (interior), duplicated
        /// or reordered receipt of an honest chain is not a chain and is rejected.
        #[test]
        fn dropped_duplicated_reordered_runs_are_not_chains() {
            property(mutated_chains(), |_cx, (run, mutation): (Vec<Receipt>, Mutation)| {
                let attacked = mutated(&run, mutation);
                let report = verify_chain(&attacked);
                prop_assert!(!is_chain(&attacked), "{mutation:?} still a chain");
                prop_assert!(!report.is_valid(), "{mutation:?}: {report:?}");
                prop_assert_eq!(report.is_valid(), is_chain(&attacked));
            })
            .check();
        }
    }
}
