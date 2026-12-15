//! Signing each capture at capture time (#4): one v1 receipt per completed exchange.
//!
//! [`Capturer`](crate::capture::Capturer) calls [`ReceiptSigner::sign_capture`] from the one place
//! every completed capture funnels through (`ExchangeShared::store`), before and independent of
//! whether the in-memory store accepts the capture: the receipt file is the durable record.
//! Signing never alters or fails the exchange it describes — a capture the receipt format cannot
//! encode (docs/receipt.md, "Captures the format cannot encode") gets no receipt and is counted by
//! [`RefusalReason`], and an IO failure writing one is counted the same way. Nothing here logs a
//! body, a header or private key bytes; a refusal logs its reason and count only.
//!
//! Files per sequence number `N` (zero-padded to 20 digits, never overwritten):
//! `<N>.receipt` holds the canonical receipt bytes and `<N>.receipt.salts` beside it holds the 64
//! raw salt bytes (`salt1 || salt2`), salts first so a crash can leave orphan salts but never a
//! receipt whose parts cannot be disclosed. The sidecar is interim "kept next to it" storage
//! (docs/receipt.md); #16 owns disclosure packaging and may replace it.

use crate::capture::Capture;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Why [`ReceiptSigner::sign_capture`] wrote no receipt. The first four are docs/receipt.md's
/// writer refusal reasons; the rest group this writer's own failures honestly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    /// The method is outside 1–16 upper-case ASCII letters.
    Method,
    /// The path is outside the format's printable-ASCII, `/`-first range.
    Path,
    /// The status is outside 100–599 (including [`NO_RESPONSE`](crate::capture::NO_RESPONSE)).
    Status,
    /// A time does not fit in `u64` nanoseconds.
    Time,
    /// The flags carry a bit other than truncated (not reachable from a captured exchange today).
    Flags,
    /// The split or parts are outside what v1 allows (not reachable today: always split 0, two parts).
    Split,
    /// The receipt and salts files could not be written, or every sequence tried already existed.
    Write,
    /// Anything else (a CSPRNG failure, or a receipt error with no format reason) — a bug signal.
    Internal,
}

impl RefusalReason {
    /// The reason's name, as counted and logged.
    pub fn as_str(&self) -> &'static str {
        match self {
            RefusalReason::Method => "method",
            RefusalReason::Path => "path",
            RefusalReason::Status => "status",
            RefusalReason::Time => "time",
            RefusalReason::Flags => "flags",
            RefusalReason::Split => "split",
            RefusalReason::Write => "write",
            RefusalReason::Internal => "internal",
        }
    }
}

/// A snapshot of [`ReceiptSigner::refusals`]: how many captures signing refused, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefusalCounts {
    /// Refused for `method`.
    pub method: u64,
    /// Refused for `path`.
    pub path: u64,
    /// Refused for `status`.
    pub status: u64,
    /// Refused for `time`.
    pub time: u64,
    /// Refused for `flags`.
    pub flags: u64,
    /// Refused for `split` or the parts.
    pub split: u64,
    /// Refused for `write`.
    pub write: u64,
    /// Refused for `internal`.
    pub internal: u64,
}

/// The refusal counters inside a [`ReceiptSigner`], one atomic per reason.
#[derive(Default)]
struct Counters {
    method: AtomicU64,
    path: AtomicU64,
    status: AtomicU64,
    time: AtomicU64,
    flags: AtomicU64,
    split: AtomicU64,
    write: AtomicU64,
    internal: AtomicU64,
}

impl Counters {
    /// Counts one refusal of `reason` and returns its count since startup.
    fn add(&self, reason: RefusalReason) -> u64 {
        match reason {
            RefusalReason::Method => self.method.fetch_add(1, Ordering::Relaxed),
            RefusalReason::Path => self.path.fetch_add(1, Ordering::Relaxed),
            RefusalReason::Status => self.status.fetch_add(1, Ordering::Relaxed),
            RefusalReason::Time => self.time.fetch_add(1, Ordering::Relaxed),
            RefusalReason::Flags => self.flags.fetch_add(1, Ordering::Relaxed),
            RefusalReason::Split => self.split.fetch_add(1, Ordering::Relaxed),
            RefusalReason::Write => self.write.fetch_add(1, Ordering::Relaxed),
            RefusalReason::Internal => self.internal.fetch_add(1, Ordering::Relaxed),
        }
        .saturating_add(1)
    }

    fn snapshot(&self) -> RefusalCounts {
        RefusalCounts {
            method: self.method.load(Ordering::Relaxed),
            path: self.path.load(Ordering::Relaxed),
            status: self.status.load(Ordering::Relaxed),
            time: self.time.load(Ordering::Relaxed),
            flags: self.flags.load(Ordering::Relaxed),
            split: self.split.load(Ordering::Relaxed),
            write: self.write.load(Ordering::Relaxed),
            internal: self.internal.load(Ordering::Relaxed),
        }
    }
}

/// [`ReceiptSigner::from_user_key`] refused the key: it does not parse as the Ed25519 PKCS#8 key
/// it claims to be. Carries no key bytes.
#[derive(Debug, thiserror::Error)]
#[error("the signing key is not a usable Ed25519 key")]
pub struct SigningKeyError;

/// Signs captures into v1 receipts in a directory. Held by the
/// [`Capturer`](crate::capture::Capturer) behind an `Arc`; cheap to clone the `Arc`, never the key.
pub struct ReceiptSigner {
    key_pair: Ed25519KeyPair,
    signer: [u8; reseetz_receipt::SIGNER_LEN],
    dir: PathBuf,
    next_seq: AtomicU64,
    next_temp: AtomicU64,
    counters: Counters,
}

impl std::fmt::Debug for ReceiptSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The public key and directory only: never the private key.
        f.debug_struct("ReceiptSigner").field("signer", &self.signer).field("dir", &self.dir).finish_non_exhaustive()
    }
}

impl ReceiptSigner {
    /// A signer with an already-parsed key pair, its public key, and the receipt directory
    /// receipts are written into. The directory is made (recursively) by the first write. The
    /// sequence starts past any receipts already in it (a restarted proxy continues where the
    /// last one stopped); the never-overwrite write still guards every name it tries.
    pub fn new(key_pair: Ed25519KeyPair, signer_pubkey: [u8; reseetz_receipt::SIGNER_LEN], dir: PathBuf) -> Self {
        let next_seq = first_free_seq(&dir);
        ReceiptSigner {
            key_pair,
            signer: signer_pubkey,
            dir,
            next_seq: AtomicU64::new(next_seq),
            next_temp: AtomicU64::new(0),
            counters: Counters::default(),
        }
    }

    /// A signer from a loaded [`UserKey`](reseetz_tls::userkey::UserKey), checked once here
    /// (`pkcs8` → `from_pkcs8`, and the pair's public key must be the key's) so a bad key fails at
    /// startup, not on the first exchange. Private bytes are never logged.
    pub fn from_user_key(key: &reseetz_tls::userkey::UserKey, dir: PathBuf) -> Result<Self, SigningKeyError> {
        let key_pair = Ed25519KeyPair::from_pkcs8(key.pkcs8()).map_err(|_| SigningKeyError)?;
        let mut signer = [0u8; reseetz_receipt::SIGNER_LEN];
        signer.copy_from_slice(key_pair.public_key().as_ref());
        if signer.as_slice() != key.public_key() {
            return Err(SigningKeyError);
        }
        Ok(Self::new(key_pair, signer, dir))
    }

    /// The 32-byte Ed25519 public key receipts are signed with.
    pub fn public_key(&self) -> [u8; reseetz_receipt::SIGNER_LEN] {
        self.signer
    }

    /// How many captures signing has refused, by reason.
    pub fn refusals(&self) -> RefusalCounts {
        self.counters.snapshot()
    }

    /// Counts and logs one refusal (reason and count only — never a method, path, body or header)
    /// and returns the reason, for the caller to hand back.
    fn refuse(&self, reason: RefusalReason) -> RefusalReason {
        let count = self.counters.add(reason);
        tracing::warn!(reason = reason.as_str(), refusal_count = count, "receipt signing refused: exchange unaffected");
        reason
    }

    /// Signs `capture` and writes its receipt and salts sidecar, returning the receipt's path.
    /// A capture the format cannot encode, or a failed write, is refused by reason (counted and
    /// logged) and writes no receipt file. Salts are 32 fresh CSPRNG bytes per part
    /// (`ring::rand::SystemRandom`, never a non-cryptographic generator).
    pub fn sign_capture(&self, capture: &Capture) -> Result<PathBuf, RefusalReason> {
        let started_ns = u64::try_from(capture.started.as_nanos()).map_err(|_| self.refuse(RefusalReason::Time))?;
        let elapsed_ns = u64::try_from(capture.elapsed.as_nanos()).map_err(|_| self.refuse(RefusalReason::Time))?;

        let mut salts = [[0u8; reseetz_receipt::SALT_LEN]; 2];
        let rng = SystemRandom::new();
        for salt in &mut salts {
            rng.fill(salt).map_err(|_| self.refuse(RefusalReason::Internal))?;
        }

        let body = reseetz_receipt::Body {
            capture: reseetz_receipt::Capture {
                method: capture.method.clone(),
                path: capture.path.clone(),
                status: u64::from(capture.status),
                started_ns,
                elapsed_ns,
                flags: if capture.truncated { reseetz_receipt::FLAG_TRUNCATED } else { 0 },
            },
            split: reseetz_receipt::SPLIT_WHOLE_BODIES,
            parts: vec![
                reseetz_receipt::Part {
                    kind: reseetz_receipt::PART_KIND_REQUEST_BODY,
                    commitment: reseetz_receipt::commitment(reseetz_receipt::PART_KIND_REQUEST_BODY, 0, &salts[0], &capture.request_body),
                },
                reseetz_receipt::Part {
                    kind: reseetz_receipt::PART_KIND_RESPONSE_BODY,
                    commitment: reseetz_receipt::commitment(reseetz_receipt::PART_KIND_RESPONSE_BODY, 1, &salts[1], &capture.response_body),
                },
            ],
        };
        // `Receipt::build` validates and encodes the body first (the writer applying the
        // verifier's predicates); its typed error is the refusal reason.
        let receipt = reseetz_receipt::Receipt::build(&body, self.signer, |message| {
            let mut signature = [0u8; reseetz_receipt::SIGNATURE_LEN];
            signature.copy_from_slice(self.key_pair.sign(message).as_ref());
            signature
        })
        .map_err(|e| self.refuse(reason_of(e)))?;

        let mut salts_bytes = Vec::with_capacity(salts[0].len() + salts[1].len());
        salts_bytes.extend_from_slice(&salts[0]);
        salts_bytes.extend_from_slice(&salts[1]);
        self.write_pair(&salts_bytes, &receipt.encode()).map_err(|_| self.refuse(RefusalReason::Write))
    }

    /// Writes the salts sidecar then the receipt for the next free sequence, trying at most 16
    /// sequences. Each file is atomic and never-overwrite (see [`write_new_atomic`]); a sequence
    /// whose receipt already exists is left exactly as it is, salts written for it on the way are
    /// removed again, and the next sequence is tried.
    fn write_pair(&self, salts: &[u8], receipt: &[u8]) -> std::io::Result<PathBuf> {
        std::fs::create_dir_all(&self.dir)?;
        for _ in 0..16 {
            let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
            let base = format!("{seq:020}");
            let salts_path = self.dir.join(format!("{base}.receipt.salts"));
            match write_new_atomic(&self.dir, &salts_path, salts, &self.next_temp) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
            let receipt_path = self.dir.join(format!("{base}.receipt"));
            match write_new_atomic(&self.dir, &receipt_path, receipt, &self.next_temp) {
                Ok(()) => return Ok(receipt_path),
                Err(e) => {
                    // The pair is ours alone (this sequence, hard-linked above): take the salts
                    // back out rather than leave them beside a receipt that is not theirs.
                    let _ = std::fs::remove_file(&salts_path);
                    if e.kind() == ErrorKind::AlreadyExists {
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(std::io::Error::new(ErrorKind::AlreadyExists, "no free receipt sequence in 16 tries"))
    }
}

/// One past the highest sequence already in `dir` (receipts and salts sidecars alike), so a
/// restarted signer does not spend its bounded retries walking over the last run's files. A
/// missing or unreadable directory starts at 0; the writes themselves refuse by `write`.
fn first_free_seq(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut highest: Option<u64> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let stem = name.strip_suffix(".receipt.salts").or_else(|| name.strip_suffix(".receipt")).unwrap_or(name);
        if let Ok(seq) = stem.parse::<u64>() {
            highest = Some(highest.map_or(seq, |h: u64| h.max(seq)));
        }
    }
    highest.map_or(0, |h| h.saturating_add(1))
}

/// Maps a receipt-format refusal to this writer's reason. Anything without a format reason is
/// `internal`: the writer only ever builds split 0 with two parts, so reaching it is a bug.
fn reason_of(error: reseetz_receipt::Error) -> RefusalReason {
    match error {
        reseetz_receipt::Error::BadMethod => RefusalReason::Method,
        reseetz_receipt::Error::BadPath => RefusalReason::Path,
        reseetz_receipt::Error::BadStatus => RefusalReason::Status,
        reseetz_receipt::Error::BadFlags => RefusalReason::Flags,
        reseetz_receipt::Error::UnsupportedSplit(_) | reseetz_receipt::Error::TooManyParts | reseetz_receipt::Error::BadPartKinds => {
            RefusalReason::Split
        }
        _ => RefusalReason::Internal,
    }
}

/// Writes `bytes` to `final_path` atomically and never overwriting: write a unique temp file in
/// the same directory, then hard-link it to the final name (which fails if the name exists) and
/// remove the temp. A reader sees either no file or the whole file.
fn write_new_atomic(dir: &Path, final_path: &Path, bytes: &[u8], next_temp: &AtomicU64) -> std::io::Result<()> {
    for _ in 0..16 {
        let n = next_temp.fetch_add(1, Ordering::Relaxed);
        let temp = dir.join(format!(".reseetz-tmp-{}-{n}", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = match options.open(&temp) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let written = file.write_all(bytes);
        drop(file);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(e);
        }
        let linked = std::fs::hard_link(&temp, final_path);
        let _ = std::fs::remove_file(&temp);
        return linked;
    }
    Err(std::io::Error::new(ErrorKind::AlreadyExists, "no free temp name in 16 tries"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Capture, NO_RESPONSE};
    use std::time::Duration;

    fn capture() -> Capture {
        Capture {
            method: "POST".into(),
            path: "/v1/messages".into(),
            request_body: b"request-body".to_vec(),
            response_body: b"response-body".to_vec(),
            status: 200,
            started: Duration::new(1_780_000_000, 250_000_000),
            elapsed: Duration::from_millis(1_250),
            truncated: false,
        }
    }

    fn key_pair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("32-byte seed")
    }

    fn pubkey(pair: &Ed25519KeyPair) -> [u8; reseetz_receipt::SIGNER_LEN] {
        let mut out = [0u8; reseetz_receipt::SIGNER_LEN];
        out.copy_from_slice(pair.public_key().as_ref());
        out
    }

    fn signer(dir: PathBuf, seed: u8) -> ReceiptSigner {
        let pair = key_pair(seed);
        let public = pubkey(&pair);
        ReceiptSigner::new(pair, public, dir)
    }

    fn dir_entries(dir: &Path) -> Vec<PathBuf> {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).expect("read dir").map(|e| e.expect("entry").path()).collect();
        entries.sort();
        entries
    }

    /// The `(salt, content)` pair for `index`, read from a receipt's salts sidecar.
    fn sidecar_salt(salts: &[u8], index: usize) -> [u8; reseetz_receipt::SALT_LEN] {
        let start = index * reseetz_receipt::SALT_LEN;
        let mut salt = [0u8; reseetz_receipt::SALT_LEN];
        salt.copy_from_slice(salts.get(start..start + reseetz_receipt::SALT_LEN).expect("64 salt bytes"));
        salt
    }

    #[test]
    fn a_signed_capture_round_trips_through_parse_and_disclosure() {
        let scratch = reseetz_testkit::Scratch::new("sign-roundtrip");
        let dir = scratch.path().join("receipts");
        let pair = key_pair(3);
        let expected_signer = pubkey(&pair);
        let signer = ReceiptSigner::new(pair, expected_signer, dir.clone());
        let c = capture();

        let receipt_path = signer.sign_capture(&c).expect("signs");
        assert_eq!(receipt_path, dir.join("00000000000000000000.receipt"));
        let entries = dir_entries(&dir);
        assert_eq!(entries.len(), 2, "{entries:?}");
        let salts = std::fs::read(dir.join("00000000000000000000.receipt.salts")).expect("salts");
        assert_eq!(salts.len(), 2 * reseetz_receipt::SALT_LEN);

        let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(&receipt_path).expect("receipt")).expect("parses");
        assert_eq!(receipt.signer, expected_signer);
        assert_eq!(signer.public_key(), expected_signer);
        assert_eq!(receipt.body.capture.method, "POST");
        assert_eq!(receipt.body.capture.path, "/v1/messages");
        assert_eq!(receipt.body.capture.status, 200);
        assert_eq!(receipt.check_disclosed(0, reseetz_receipt::PART_KIND_REQUEST_BODY, &sidecar_salt(&salts, 0), &c.request_body), Ok(()));
        assert_eq!(
            receipt.check_disclosed(1, reseetz_receipt::PART_KIND_RESPONSE_BODY, &sidecar_salt(&salts, 1), &c.response_body),
            Ok(())
        );
        assert_eq!(signer.refusals(), RefusalCounts::default());
    }

    #[test]
    fn changing_any_stored_byte_breaks_the_receipt() {
        let scratch = reseetz_testkit::Scratch::new("sign-tamper");
        let signer = signer(scratch.path().to_path_buf(), 4);
        let c = capture();
        let receipt_path = signer.sign_capture(&c).expect("signs");
        let receipt_bytes = std::fs::read(&receipt_path).expect("receipt");
        let receipt = reseetz_receipt::Receipt::parse(&receipt_bytes).expect("parses");
        let salts = std::fs::read(scratch.join("00000000000000000000.receipt.salts")).expect("salts");

        // One changed byte of either stored body no longer matches its commitment.
        for (index, kind, body) in
            [(0, reseetz_receipt::PART_KIND_REQUEST_BODY, &c.request_body), (1, reseetz_receipt::PART_KIND_RESPONSE_BODY, &c.response_body)]
        {
            let mut changed = body.clone();
            changed[0] ^= 0x01;
            assert_eq!(
                receipt.check_disclosed(index, kind, &sidecar_salt(&salts, index), &changed),
                Err(reseetz_receipt::Error::CommitmentMismatch),
                "index {index}"
            );
        }

        // One changed byte of the receipt file fails it outright.
        for at in [0, receipt_bytes.len() / 2, receipt_bytes.len() - 1] {
            let mut changed = receipt_bytes.clone();
            changed[at] ^= 0x01;
            assert!(reseetz_receipt::Receipt::parse(&changed).is_err(), "byte {at} flip was accepted");
        }
    }

    #[test]
    fn unencodable_captures_are_refused_by_reason_and_write_nothing() {
        let scratch = reseetz_testkit::Scratch::new("sign-refuse");
        let signer = signer(scratch.path().to_path_buf(), 5);

        let mut c = capture();
        c.method = "post".into();
        assert_eq!(signer.sign_capture(&c), Err(RefusalReason::Method));
        assert_eq!(signer.refusals().method, 1);

        let mut c = capture();
        c.status = NO_RESPONSE;
        assert_eq!(signer.sign_capture(&c), Err(RefusalReason::Status));
        assert_eq!(signer.refusals().status, 1);

        let mut c = capture();
        c.started = Duration::MAX;
        assert_eq!(signer.sign_capture(&c), Err(RefusalReason::Time));
        assert_eq!(signer.refusals().time, 1);

        assert!(dir_entries(scratch.path()).is_empty(), "a refusal writes no files");
    }

    #[test]
    fn an_existing_receipt_is_never_overwritten() {
        let scratch = reseetz_testkit::Scratch::new("sign-seq");
        let dir = scratch.path().to_path_buf();
        let existing = dir.join("00000000000000000000.receipt");
        std::fs::write(&existing, b"someone else's receipt").expect("pre-create");

        let signer = signer(dir.clone(), 6);
        let receipt_path = signer.sign_capture(&capture()).expect("signs at a later sequence");
        assert_eq!(receipt_path, dir.join("00000000000000000001.receipt"));
        assert_eq!(std::fs::read(&existing).expect("existing"), b"someone else's receipt");
        assert!(!dir.join("00000000000000000000.receipt.salts").exists(), "no salts left beside the untouched receipt");
        assert!(dir.join("00000000000000000001.receipt.salts").exists());
        assert!(reseetz_receipt::Receipt::parse(&std::fs::read(&receipt_path).expect("receipt")).is_ok());
    }

    #[test]
    fn a_new_signer_continues_after_the_receipts_already_there() {
        let scratch = reseetz_testkit::Scratch::new("sign-restart");
        let dir = scratch.path().to_path_buf();
        let first = signer(dir.clone(), 8);
        let one = first.sign_capture(&capture()).expect("first run signs");
        drop(first);

        let second = signer(dir.clone(), 8);
        let two = second.sign_capture(&capture()).expect("restarted signer signs");
        assert_eq!(one, dir.join("00000000000000000000.receipt"));
        assert_eq!(two, dir.join("00000000000000000001.receipt"));
        assert!(reseetz_receipt::Receipt::parse(&std::fs::read(&one).expect("first receipt")).is_ok());
        assert!(reseetz_receipt::Receipt::parse(&std::fs::read(&two).expect("second receipt")).is_ok());
    }

    #[test]
    fn truncated_captures_carry_the_flag() {
        let scratch = reseetz_testkit::Scratch::new("sign-truncated");
        let signer = signer(scratch.path().to_path_buf(), 7);
        let mut c = capture();
        c.truncated = true;
        let path = signer.sign_capture(&c).expect("signs");
        let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(path).expect("receipt")).expect("parses");
        assert_eq!(receipt.body.capture.flags, reseetz_receipt::FLAG_TRUNCATED);
    }

    #[cfg(unix)]
    #[test]
    fn from_user_key_signs_with_the_keys_public_key() {
        let scratch = reseetz_testkit::Scratch::new("sign-userkey");
        let key_path = scratch.join("key.pk8");
        let key = reseetz_tls::userkey::create(&key_path).expect("create key");
        let dir = scratch.path().join("receipts");
        let signer = ReceiptSigner::from_user_key(&key, dir.clone()).expect("signer from user key");
        let path = signer.sign_capture(&capture()).expect("signs");
        let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(path).expect("receipt")).expect("parses");
        assert_eq!(receipt.signer.as_slice(), key.public_key());
    }
}
