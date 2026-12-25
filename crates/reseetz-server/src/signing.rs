//! Signing each capture at capture time (#4): one chained receipt per completed exchange —
//! version 3, cut into Messages parts, when the exchange cuts exactly, and version 2 over the
//! whole bodies otherwise (docs/receipt.md, "Version 3").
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
//! `<N>.receipt` holds the canonical receipt bytes and `<N>.receipt.salts` beside it holds the
//! raw salt bytes — 32 bytes per part, concatenated in part order — salts first so a crash can
//! leave orphan salts but never a receipt whose parts cannot be disclosed. The sidecar is
//! interim "kept next to it" storage (docs/receipt.md); #16 owns disclosure packaging and may
//! replace it.
//!
//! Durability (#120): each file is fsynced before it is linked to its name, and the directory is
//! fsynced once after both links, so [`ReceiptSigner::sign_capture`] returns a path only for a
//! receipt that survives a crash or power cut (on Unix: Windows has no directory fsync). On restart, a highest-numbered receipt that does
//! not verify (empty or cut short by a crash before this fix, or damaged since) is skipped and
//! logged: the chain continues from the last receipt that verifies, and the skipped sequence is a
//! visible gap (docs/receipt.md, "Restart after a crash").

use crate::capture::Capture;
use reseetz_core::clock::lock;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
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
    /// The split or parts are outside what the format allows (not reachable today: the cut
    /// yields only valid split-1 parts, and the fallback only valid split-0 ones).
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

/// The chain state under one mutex: the next sequence, the hash of the last receipt written,
/// and the refused-total sample taken for it. seq, prev and the refused difference are
/// allocated together under this lock and held across the write, so concurrent exchanges can
/// never interleave a sequence with another receipt's link. The filename sequence and the
/// body `seq` are the same number.
struct ChainState {
    next_seq: u64,
    prev: [u8; reseetz_receipt::CHAIN_HASH_LEN],
    refused_seen: u64,
}

/// Signs captures into chained v2/v3 receipts in a directory. Held by the
/// [`Capturer`](crate::capture::Capturer) behind an `Arc`; cheap to clone the `Arc`, never the key.
pub struct ReceiptSigner {
    key_pair: Ed25519KeyPair,
    signer: [u8; reseetz_receipt::SIGNER_LEN],
    dir: PathBuf,
    chain: Mutex<ChainState>,
    next_temp: AtomicU64,
    counters: Counters,
    skipped_at_start: Vec<u64>,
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
    /// sequence starts past any receipts already in it and `prev` is seeded from the highest
    /// existing receipt (a restarted proxy continues its chain where the last one stopped);
    /// the never-overwrite write still guards every name it writes.
    pub fn new(key_pair: Ed25519KeyPair, signer_pubkey: [u8; reseetz_receipt::SIGNER_LEN], dir: PathBuf) -> Self {
        let Scan { next_seq, prev, skipped } = scan_receipt_dir(&dir);
        for seq in &skipped {
            // The sequence only: never the file's bytes.
            tracing::warn!(seq, "receipt does not verify: skipped on restart; the chain continues from the last receipt that does");
        }
        ReceiptSigner {
            key_pair,
            signer: signer_pubkey,
            dir,
            chain: Mutex::new(ChainState { next_seq, prev, refused_seen: 0 }),
            next_temp: AtomicU64::new(0),
            counters: Counters::default(),
            skipped_at_start: skipped,
        }
    }

    /// The sequences of the receipts the start-up scan skipped because they do not verify,
    /// highest first: the files above the receipt this signer's chain continues from. Each was
    /// logged when the signer was made. Their files are left as they are, never overwritten.
    pub fn skipped_at_start(&self) -> &[u64] {
        &self.skipped_at_start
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

    /// Signs `capture` and writes its chained receipt (version 3 cut into Messages parts when
    /// the capture cuts exactly, version 2 over the whole bodies otherwise) and
    /// salts sidecar, returning the receipt's path. `refused_total` is the capture store's
    /// monotonic refused total, sampled by the caller immediately before this call (before
    /// this capture's own push): the receipt's `refused` is that sample minus the sample taken
    /// for the previous receipt this signer wrote, so a refusal caused by this capture's own
    /// push lands in the next receipt's field. A capture the format cannot encode, or a failed
    /// write, is refused by reason (counted and logged) and writes no receipt file. Salts are
    /// 32 fresh CSPRNG bytes per part (`ring::rand::SystemRandom`, never a non-cryptographic
    /// generator).
    ///
    /// Chain state advances only as the spec (docs/receipt.md, version 2) says: on a
    /// successful write, `prev` becomes this receipt's hash and the refused sample is taken
    /// as seen; on a write refusal both are unchanged and the sequence is skipped, a visible
    /// gap rather than a forged link. A format refusal happens before any sequence is
    /// allocated, so it consumes none.
    pub fn sign_capture(&self, capture: &Capture, refused_total: u64) -> Result<PathBuf, RefusalReason> {
        let started_ns = u64::try_from(capture.started.as_nanos()).map_err(|_| self.refuse(RefusalReason::Time))?;
        let elapsed_ns = u64::try_from(capture.elapsed.as_nanos()).map_err(|_| self.refuse(RefusalReason::Time))?;

        let rng = SystemRandom::new();
        // Cut the exchange into Messages parts when it cuts exactly; anything else (truncated,
        // not JSON, an unexpected SSE shape) falls back to the whole-body split-0 receipt.
        let (split, parts, salts_bytes) = if let Some(contents) = crate::cut::cut(capture) {
            let mut parts = Vec::with_capacity(contents.len());
            let mut salts_bytes = Vec::with_capacity(contents.len().saturating_mul(reseetz_receipt::SALT_LEN));
            for (index, (kind, content)) in contents.iter().enumerate() {
                let mut salt = [0u8; reseetz_receipt::SALT_LEN];
                rng.fill(&mut salt).map_err(|_| self.refuse(RefusalReason::Internal))?;
                salts_bytes.extend_from_slice(&salt);
                let index64 = u64::try_from(index).map_err(|_| self.refuse(RefusalReason::Internal))?;
                parts.push(reseetz_receipt::Part { kind: *kind, commitment: reseetz_receipt::commitment(*kind, index64, &salt, content) });
            }
            (reseetz_receipt::SPLIT_MESSAGES, parts, salts_bytes)
        } else {
            let mut salts = [[0u8; reseetz_receipt::SALT_LEN]; 2];
            for salt in &mut salts {
                rng.fill(salt).map_err(|_| self.refuse(RefusalReason::Internal))?;
            }
            let mut salts_bytes = Vec::with_capacity(2 * reseetz_receipt::SALT_LEN);
            salts_bytes.extend_from_slice(&salts[0]);
            salts_bytes.extend_from_slice(&salts[1]);
            let parts = vec![
                reseetz_receipt::Part {
                    kind: reseetz_receipt::PART_KIND_REQUEST_BODY,
                    commitment: reseetz_receipt::commitment(reseetz_receipt::PART_KIND_REQUEST_BODY, 0, &salts[0], &capture.request_body),
                },
                reseetz_receipt::Part {
                    kind: reseetz_receipt::PART_KIND_RESPONSE_BODY,
                    commitment: reseetz_receipt::commitment(reseetz_receipt::PART_KIND_RESPONSE_BODY, 1, &salts[1], &capture.response_body),
                },
            ];
            (reseetz_receipt::SPLIT_WHOLE_BODIES, parts, salts_bytes)
        };

        // Allocate seq/prev/refused and hold the allocation across build and write: releasing
        // it in between would let a concurrent exchange take the next seq against the same
        // prev, forging a fork in the chain.
        let mut chain = lock(&self.chain);
        let seq = chain.next_seq;
        let refused = refused_total.saturating_sub(chain.refused_seen);
        let body = reseetz_receipt::Body {
            capture: reseetz_receipt::Capture {
                method: capture.method.clone(),
                path: capture.path.clone(),
                status: u64::from(capture.status),
                started_ns,
                elapsed_ns,
                flags: if capture.truncated { reseetz_receipt::FLAG_TRUNCATED } else { 0 },
            },
            split,
            parts,
            chain: Some(reseetz_receipt::ChainFields { seq, prev: chain.prev, refused }),
        };
        // `Receipt::build` validates and encodes the body first (the writer applying the
        // verifier's predicates); its typed error is the refusal reason.
        let receipt = reseetz_receipt::Receipt::build(&body, self.signer, |message| {
            let mut signature = [0u8; reseetz_receipt::SIGNATURE_LEN];
            signature.copy_from_slice(self.key_pair.sign(message).as_ref());
            signature
        })
        .map_err(|e| self.refuse(reason_of(e)))?;

        if let Ok(path) = self.write_pair(seq, &salts_bytes, &receipt.encode()) {
            chain.next_seq = seq.saturating_add(1);
            chain.prev = receipt.chain_hash();
            chain.refused_seen = refused_total;
            Ok(path)
        } else {
            // Skip the sequence (a visible gap); prev and refused_seen stay, so the next
            // receipt links to the last one actually written and carries every refusal
            // since it.
            chain.next_seq = seq.saturating_add(1);
            Err(self.refuse(RefusalReason::Write))
        }
    }

    /// Writes the salts sidecar then the receipt for `seq`, durably. Each file is atomic,
    /// fsynced and never-overwrite (see [`write_new_atomic`]); an existing file at `seq` is left
    /// exactly as it is and the write fails, and salts written for a receipt that then fails are
    /// removed again. After both links the directory is fsynced once, so both names are durable
    /// before this returns; if that fsync fails, both files are taken out again and the write
    /// fails, so no receipt the chain did not advance past is left under its name. The directory
    /// is then fsynced again, so a crash right after cannot bring the removed names back. That
    /// one is best effort: if it fails too, a crash can still bring the receipt back
    /// (docs/receipt.md, "Restart after a crash").
    fn write_pair(&self, seq: u64, salts: &[u8], receipt: &[u8]) -> std::io::Result<PathBuf> {
        self.write_pair_with(seq, salts, receipt, sync_dir)
    }

    /// [`write_pair`](Self::write_pair) with the directory fsync passed in, so a test can fail it.
    fn write_pair_with(
        &self,
        seq: u64,
        salts: &[u8],
        receipt: &[u8],
        sync_dir: impl Fn(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<PathBuf> {
        if !self.dir.is_dir() {
            std::fs::create_dir_all(&self.dir)?;
            // The new directory's own name, in its parent, is durable too.
            if let Some(parent) = self.dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                sync_dir(parent)?;
            }
        }
        let base = format!("{seq:020}");
        let salts_path = self.dir.join(format!("{base}.receipt.salts"));
        write_new_atomic(&self.dir, &salts_path, salts, &self.next_temp)?;
        let receipt_path = self.dir.join(format!("{base}.receipt"));
        let written = write_new_atomic(&self.dir, &receipt_path, receipt, &self.next_temp).and_then(|()| {
            sync_dir(&self.dir).inspect_err(|_| {
                let _ = std::fs::remove_file(&receipt_path);
            })
        });
        match written {
            Ok(()) => Ok(receipt_path),
            Err(e) => {
                // The pair is ours alone (this sequence, hard-linked above): take the salts
                // back out rather than leave them beside a receipt that is not theirs.
                let _ = std::fs::remove_file(&salts_path);
                // Make the removals durable too. The write has failed either way.
                let _ = sync_dir(&self.dir);
                Err(e)
            }
        }
    }
}

/// What [`scan_receipt_dir`] found: where a restarted signer's chain continues.
struct Scan {
    next_seq: u64,
    prev: [u8; reseetz_receipt::CHAIN_HASH_LEN],
    /// Receipts above the one `prev` links to that do not verify, highest first.
    skipped: Vec<u64>,
}

/// Seeds a restarted signer's chain from `dir`. The sequence continues one past the highest
/// sequence already there (receipts and salts sidecars alike, so no name is ever reused). `prev`
/// is the SHA-256 of the bytes of the highest-sequence `.receipt` file that verifies: it parses
/// (format and signature, [`reseetz_receipt::Receipt::parse`]), is chained, and carries the
/// sequence its file name says. Every higher receipt that does not (a torn write, a damaged or
/// foreign file) is skipped and returned in `skipped`; with none that verifies, `prev` is the
/// genesis zeros. A missing or unreadable directory starts at 0 with genesis prev; the writes
/// themselves refuse by `write`. The refused sample always restarts at 0: a new process cannot
/// know a dead process's store refusals, so its first receipt carries the refusals since this
/// store/process began (docs/receipt.md, version 2).
fn scan_receipt_dir(dir: &Path) -> Scan {
    let genesis = [0u8; reseetz_receipt::CHAIN_HASH_LEN];
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Scan { next_seq: 0, prev: genesis, skipped: Vec::new() };
    };
    let mut highest: Option<u64> = None;
    let mut receipts: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let is_receipt = name.strip_suffix(".receipt").is_some() && !name.ends_with(".receipt.salts");
        let stem = name.strip_suffix(".receipt.salts").or_else(|| name.strip_suffix(".receipt")).unwrap_or(name);
        if let Ok(seq) = stem.parse::<u64>() {
            highest = Some(highest.map_or(seq, |h: u64| h.max(seq)));
            if is_receipt {
                receipts.push((seq, entry.path()));
            }
        }
    }
    let next_seq = highest.map_or(0, |h| h.saturating_add(1));
    receipts.sort_unstable_by_key(|(seq, _)| std::cmp::Reverse(*seq));
    let mut skipped = Vec::new();
    for (seq, path) in receipts {
        if let Some(prev) = std::fs::read(&path).ok().and_then(|bytes| verified_chain_hash(&bytes, seq)) {
            return Scan { next_seq, prev, skipped };
        }
        skipped.push(seq);
    }
    Scan { next_seq, prev: genesis, skipped }
}

/// The chain hash of `bytes` if they are a receipt that verifies, is chained and carries `seq`.
fn verified_chain_hash(bytes: &[u8], seq: u64) -> Option<[u8; reseetz_receipt::CHAIN_HASH_LEN]> {
    let receipt = reseetz_receipt::Receipt::parse(bytes).ok()?;
    if receipt.body.chain.as_ref().map(|chain| chain.seq) != Some(seq) {
        return None;
    }
    // The link `verify_chain` checks the next receipt's `prev` against.
    Some(receipt.chain_hash())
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
/// the same directory and fsync it, then hard-link it to the final name (which fails if the name
/// exists) and remove the temp. A reader sees either no file or the whole file, and the data is
/// on disk before the name points at it; the caller fsyncs the directory to make the name durable.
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
        let written = file.write_all(bytes).and_then(|()| sync_file(&file));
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

/// Writes `file`'s data to the device before its name is linked (Unix: a plain `fsync`). On
/// Linux that is the full flush. On macOS it reaches the drive but not past the drive's write
/// cache: the one [`sync_dir`] after the links is the `F_FULLFSYNC` that flushes that cache, this
/// data included, so a receipt costs one full flush rather than three (docs/benchmarks.md, B3).
#[cfg(unix)]
fn sync_file(file: &std::fs::File) -> std::io::Result<()> {
    rustix::fs::fsync(file).map_err(std::io::Error::from)
}

/// Elsewhere (Windows): std's `sync_all`, `FlushFileBuffers`.
#[cfg(not(unix))]
fn sync_file(file: &std::fs::File) -> std::io::Result<()> {
    file.sync_all()
}

/// Makes the names in `dir` durable, and on macOS everything fsynced before it: std's
/// `sync_all` on the directory, which is `fsync` on Linux and `F_FULLFSYNC` on macOS.
#[cfg(unix)]
fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// Elsewhere (Windows) std cannot open a directory to fsync it, so this is a no-op: each file is
/// still flushed before it is linked, but a crash can lose the newest name.
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "the same signature as the Unix glue")]
fn sync_dir(_dir: &Path) -> std::io::Result<()> {
    Ok(())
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
        salt.copy_from_slice(salts.get(start..start + reseetz_receipt::SALT_LEN).expect("enough salt bytes"));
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

        let receipt_path = signer.sign_capture(&c, 0).expect("signs");
        assert_eq!(receipt_path, dir.join("00000000000000000000.receipt"));
        let entries = dir_entries(&dir);
        assert_eq!(entries.len(), 2, "{entries:?}");
        let salts = std::fs::read(dir.join("00000000000000000000.receipt.salts")).expect("salts");
        assert_eq!(salts.len(), 2 * reseetz_receipt::SALT_LEN);

        let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(&receipt_path).expect("receipt")).expect("parses");
        assert_eq!(receipt.version, reseetz_receipt::VERSION_V2);
        assert_eq!(
            receipt.body.chain,
            Some(reseetz_receipt::ChainFields { seq: 0, prev: [0u8; reseetz_receipt::CHAIN_HASH_LEN], refused: 0 }),
            "the first receipt a signer writes is the genesis receipt"
        );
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
        let receipt_path = signer.sign_capture(&c, 0).expect("signs");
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
        assert_eq!(signer.sign_capture(&c, 0), Err(RefusalReason::Method));
        assert_eq!(signer.refusals().method, 1);

        let mut c = capture();
        c.status = NO_RESPONSE;
        assert_eq!(signer.sign_capture(&c, 0), Err(RefusalReason::Status));
        assert_eq!(signer.refusals().status, 1);

        let mut c = capture();
        c.started = Duration::MAX;
        assert_eq!(signer.sign_capture(&c, 0), Err(RefusalReason::Time));
        assert_eq!(signer.refusals().time, 1);

        assert!(dir_entries(scratch.path()).is_empty(), "a refusal writes no files");

        // A format refusal allocates no sequence: the next signed capture is still seq 0.
        let path = signer.sign_capture(&capture(), 0).expect("signs after refusals");
        assert_eq!(path, scratch.join("00000000000000000000.receipt"));
    }

    #[test]
    fn the_refused_field_is_the_difference_between_consecutive_samples() {
        let scratch = reseetz_testkit::Scratch::new("sign-refused-diff");
        let signer = signer(scratch.path().to_path_buf(), 11);
        let c = capture();
        // First receipt: refused is the sample itself (refusals since this signer began).
        let first_path = signer.sign_capture(&c, 5).expect("first signs");
        // Second: only what accumulated since the first sample.
        let second_path = signer.sign_capture(&c, 7).expect("second signs");

        let first = reseetz_receipt::Receipt::parse(&std::fs::read(&first_path).expect("first receipt")).expect("parses");
        let second = reseetz_receipt::Receipt::parse(&std::fs::read(&second_path).expect("second receipt")).expect("parses");
        assert_eq!(first.body.chain.map(|ch| (ch.seq, ch.refused)), Some((0, 5)));
        assert_eq!(second.body.chain.map(|ch| (ch.seq, ch.refused)), Some((1, 2)));
        assert_eq!(second.body.chain.expect("chained").prev, first.chain_hash());
        let report = reseetz_receipt::verify_chain(&[first, second]);
        assert!(report.is_valid(), "{report:?}");
        assert_eq!(report.total_refused, 7);
    }

    #[test]
    fn an_existing_receipt_is_never_overwritten() {
        let scratch = reseetz_testkit::Scratch::new("sign-seq");
        let dir = scratch.path().to_path_buf();
        let existing = dir.join("00000000000000000000.receipt");
        std::fs::write(&existing, b"someone else's receipt").expect("pre-create");

        let signer = signer(dir.clone(), 6);
        let receipt_path = signer.sign_capture(&capture(), 0).expect("signs at a later sequence");
        assert_eq!(receipt_path, dir.join("00000000000000000001.receipt"));
        assert_eq!(std::fs::read(&existing).expect("existing"), b"someone else's receipt");
        assert!(!dir.join("00000000000000000000.receipt.salts").exists(), "no salts left beside the untouched receipt");
        assert!(dir.join("00000000000000000001.receipt.salts").exists());
        assert!(reseetz_receipt::Receipt::parse(&std::fs::read(&receipt_path).expect("receipt")).is_ok());
    }

    #[test]
    fn a_failed_directory_fsync_removes_both_files_and_fsyncs_the_removal() {
        let scratch = reseetz_testkit::Scratch::new("sign-unsynced");
        let dir = scratch.path().to_path_buf();
        let signer = signer(dir.clone(), 13);
        // What the directory held at each fsync; every fsync fails.
        let synced = std::cell::RefCell::new(Vec::new());
        let written = signer.write_pair_with(0, b"salts", b"receipt", |synced_dir| {
            synced.borrow_mut().push(dir_entries(synced_dir));
            Err(std::io::Error::other("fsync failed"))
        });
        assert_eq!(written.expect_err("the write fails").to_string(), "fsync failed");
        let both = vec![dir.join("00000000000000000000.receipt"), dir.join("00000000000000000000.receipt.salts")];
        assert_eq!(synced.into_inner(), [both, vec![]], "the second fsync comes after both files are gone");
    }

    #[test]
    fn a_new_signer_continues_after_the_receipts_already_there() {
        let scratch = reseetz_testkit::Scratch::new("sign-restart");
        let dir = scratch.path().to_path_buf();
        let first = signer(dir.clone(), 8);
        let one = first.sign_capture(&capture(), 0).expect("first run signs");
        drop(first);

        let second = signer(dir.clone(), 8);
        let two = second.sign_capture(&capture(), 0).expect("restarted signer signs");
        assert_eq!(one, dir.join("00000000000000000000.receipt"));
        assert_eq!(two, dir.join("00000000000000000001.receipt"));
        let first = reseetz_receipt::Receipt::parse(&std::fs::read(&one).expect("first receipt")).expect("parses");
        let second = reseetz_receipt::Receipt::parse(&std::fs::read(&two).expect("second receipt")).expect("parses");
        assert_eq!(second.body.chain.map(|ch| ch.seq), Some(1), "the restarted signer continues the sequence");
        assert_eq!(second.body.chain.expect("chained").prev, first.chain_hash(), "and links to the receipt the previous run wrote last");
        assert!(reseetz_receipt::verify_chain(&[first, second]).is_valid());
    }

    fn read_receipt(path: &Path) -> reseetz_receipt::Receipt {
        reseetz_receipt::Receipt::parse(&std::fs::read(path).expect("receipt file")).expect("parses")
    }

    #[test]
    fn a_torn_last_receipt_is_skipped_on_restart_and_the_chain_continues_from_the_last_good_one() {
        type Tear = fn(&[u8]) -> Vec<u8>;
        let torn: [(&str, Tear); 3] = [
            ("empty", |_| Vec::new()),
            ("cut short", |bytes| bytes[..bytes.len() / 2].to_vec()),
            ("one byte changed", |bytes| {
                let mut changed = bytes.to_vec();
                changed[bytes.len() - 1] ^= 0x01;
                changed
            }),
        ];
        for (name, tear) in torn {
            let scratch = reseetz_testkit::Scratch::new("sign-torn");
            let dir = scratch.path().to_path_buf();
            let first = signer(dir.clone(), 9);
            let paths: Vec<PathBuf> = (0..3).map(|_| first.sign_capture(&capture(), 0).expect("first run signs")).collect();
            drop(first);
            // The crash: the last receipt's name exists but its bytes are not what was signed.
            let last = std::fs::read(&paths[2]).expect("last receipt");
            std::fs::write(&paths[2], tear(&last)).expect("tear the last receipt");

            let second = signer(dir.clone(), 9);
            assert_eq!(second.skipped_at_start(), &[2], "{name}: the torn receipt is reported");
            let next = second.sign_capture(&capture(), 0).expect("restarted signer signs");
            assert_eq!(next, dir.join("00000000000000000003.receipt"), "{name}: the torn name is never reused");
            assert_eq!(std::fs::read(&paths[2]).expect("torn file"), tear(&last), "{name}: the torn file is left as it is");

            let (r0, r1, r3) = (read_receipt(&paths[0]), read_receipt(&paths[1]), read_receipt(&next));
            assert_eq!(r3.body.chain.expect("chained").prev, r1.chain_hash(), "{name}: links to the last receipt that verifies");
            let report = reseetz_receipt::verify_chain(&[r0, r1, r3]);
            assert_eq!(
                report.problems,
                vec![reseetz_receipt::ChainProblem::MissingSeq { expected: 2, found: 3 }],
                "{name}: the lost receipt is a named gap and every link around it holds"
            );
        }
    }

    #[test]
    fn every_cut_of_the_last_receipt_is_skipped_by_the_scan() {
        let scratch = reseetz_testkit::Scratch::new("sign-torn-cuts");
        let dir = scratch.path().to_path_buf();
        let first = signer(dir.clone(), 10);
        let one = first.sign_capture(&capture(), 0).expect("signs");
        let two = first.sign_capture(&capture(), 0).expect("signs");
        drop(first);
        let link = read_receipt(&one).chain_hash();
        let whole = std::fs::read(&two).expect("last receipt");
        for len in 0..whole.len() {
            std::fs::write(&two, &whole[..len]).expect("cut");
            let scan = scan_receipt_dir(&dir);
            assert_eq!((scan.next_seq, scan.prev, scan.skipped), (2, link, vec![1]), "cut at {len} bytes");
        }
        std::fs::write(&two, &whole).expect("restore");
        let scan = scan_receipt_dir(&dir);
        assert_eq!((scan.prev, scan.skipped), (read_receipt(&two).chain_hash(), vec![]), "the whole receipt is used");
    }

    #[test]
    fn with_no_receipt_that_verifies_the_chain_restarts_from_genesis_past_every_name() {
        let scratch = reseetz_testkit::Scratch::new("sign-torn-all");
        let dir = scratch.path().to_path_buf();
        let first = signer(dir.clone(), 12);
        let zero = first.sign_capture(&capture(), 0).expect("signs");
        drop(first);
        // A valid receipt under another sequence's name does not verify there either.
        std::fs::copy(&zero, dir.join("00000000000000000004.receipt")).expect("misnamed copy");
        std::fs::write(&zero, b"").expect("tear seq 0");

        let scan = scan_receipt_dir(&dir);
        assert_eq!(scan.next_seq, 5);
        assert_eq!(scan.prev, [0u8; reseetz_receipt::CHAIN_HASH_LEN]);
        assert_eq!(scan.skipped, vec![4, 0], "highest first");
    }

    #[test]
    fn truncated_captures_carry_the_flag() {
        let scratch = reseetz_testkit::Scratch::new("sign-truncated");
        let signer = signer(scratch.path().to_path_buf(), 7);
        let mut c = capture();
        c.truncated = true;
        let path = signer.sign_capture(&c, 0).expect("signs");
        let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(path).expect("receipt")).expect("parses");
        assert_eq!(receipt.body.capture.flags, reseetz_receipt::FLAG_TRUNCATED);
    }

    #[test]
    fn hiding_the_system_part_still_verifies_and_the_secret_is_not_in_the_receipt() {
        let scratch = reseetz_testkit::Scratch::new("sign-hide-system");
        let signer = signer(scratch.path().to_path_buf(), 21);
        let secret = "SECRET-SYSTEM-PROMPT-xyz";
        let request =
            format!(r#"{{"system":"{secret}","messages":[{{"role":"user","content":"hi"}},{{"role":"assistant","content":"hello"}}]}}"#);
        let response = r#"{"id":"msg_1","type":"message","content":[{"type":"text","text":"Hi."}]}"#;
        let mut c = capture();
        c.request_body = request.into_bytes();
        c.response_body = response.as_bytes().to_vec();

        let path = signer.sign_capture(&c, 0).expect("signs");
        let receipt_bytes = std::fs::read(&path).expect("receipt file");
        let receipt = reseetz_receipt::Receipt::parse(&receipt_bytes).expect("the v3 receipt verifies");
        assert_eq!(receipt.version, reseetz_receipt::VERSION_V3);
        assert_eq!(receipt.body.split, reseetz_receipt::SPLIT_MESSAGES);
        assert_eq!(receipt.body.parts.len(), 4, "system, two messages, one response block");
        assert_eq!(
            receipt.body.parts.iter().map(|p| p.kind).collect::<Vec<_>>(),
            vec![
                reseetz_receipt::PART_KIND_SYSTEM_PROMPT,
                reseetz_receipt::PART_KIND_MESSAGE,
                reseetz_receipt::PART_KIND_MESSAGE,
                reseetz_receipt::PART_KIND_RESPONSE_BLOCK,
            ]
        );
        assert!(!String::from_utf8_lossy(&receipt_bytes).contains(secret), "the hidden part's content is not in the receipt");

        let salts = std::fs::read(scratch.join("00000000000000000000.receipt.salts")).expect("salts sidecar");
        assert_eq!(salts.len(), 4 * reseetz_receipt::SALT_LEN, "one salt per part");
        let system_part = format!("\"{secret}\"");
        let expected: [(u64, &[u8]); 4] = [
            (reseetz_receipt::PART_KIND_SYSTEM_PROMPT, system_part.as_bytes()),
            (reseetz_receipt::PART_KIND_MESSAGE, br#"{"content":"hi","role":"user"}"#),
            (reseetz_receipt::PART_KIND_MESSAGE, br#"{"content":"hello","role":"assistant"}"#),
            (reseetz_receipt::PART_KIND_RESPONSE_BLOCK, br#"{"text":"Hi.","type":"text"}"#),
        ];

        // Hiding the system part: every other part discloses against the receipt's part
        // commitments; the receipt itself still verifies (parse checked the signature).
        for (index, (kind, content)) in expected.iter().enumerate().skip(1) {
            assert_eq!(receipt.check_disclosed(index, *kind, &sidecar_salt(&salts, index), content), Ok(()), "disclosing part {index}");
        }
        // The hidden part is committed: its real content checks, a changed one does not.
        assert_eq!(receipt.check_disclosed(0, reseetz_receipt::PART_KIND_SYSTEM_PROMPT, &sidecar_salt(&salts, 0), expected[0].1), Ok(()));
        assert_eq!(
            receipt.check_disclosed(0, reseetz_receipt::PART_KIND_SYSTEM_PROMPT, &sidecar_salt(&salts, 0), b"\"changed\""),
            Err(reseetz_receipt::Error::CommitmentMismatch)
        );
    }

    #[test]
    fn uncuttable_and_truncated_exchanges_fall_back_to_v2_whole_bodies() {
        let request = r#"{"messages":[{"role":"user","content":"hi"}]}"#;
        let response = r#"{"content":[{"type":"text","text":"Hi."}]}"#;
        let cases: Vec<(&str, Vec<u8>, Vec<u8>, bool)> = vec![
            ("request is not JSON", b"not json".to_vec(), response.as_bytes().to_vec(), false),
            ("request has no messages", br#"{"model":"claude-sonnet-4-5"}"#.to_vec(), response.as_bytes().to_vec(), false),
            (
                "response is an error object",
                request.as_bytes().to_vec(),
                br#"{"type":"error","error":{"type":"x","message":"boom"}}"#.to_vec(),
                false,
            ),
            (
                "SSE error event",
                request.as_bytes().to_vec(),
                b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"x\",\"message\":\"boom\"}}\n\n".to_vec(),
                false,
            ),
            ("truncated exchange", request.as_bytes().to_vec(), response.as_bytes().to_vec(), true),
            ("empty cut", br#"{"messages":[]}"#.to_vec(), br#"{"content":[]}"#.to_vec(), false),
        ];
        for (name, request_body, response_body, truncated) in cases {
            let scratch = reseetz_testkit::Scratch::new("sign-fallback");
            let signer = signer(scratch.path().to_path_buf(), 22);
            let mut c = capture();
            c.request_body = request_body.clone();
            c.response_body = response_body.clone();
            c.truncated = truncated;
            let path = signer.sign_capture(&c, 0).unwrap_or_else(|e| panic!("{name}: refused {e:?}"));
            let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(&path).expect("receipt")).expect("parses");
            assert_eq!(receipt.version, reseetz_receipt::VERSION_V2, "{name}: v2 fallback");
            assert_eq!(receipt.body.split, reseetz_receipt::SPLIT_WHOLE_BODIES, "{name}");
            assert_eq!(
                receipt.body.parts.iter().map(|p| p.kind).collect::<Vec<_>>(),
                vec![reseetz_receipt::PART_KIND_REQUEST_BODY, reseetz_receipt::PART_KIND_RESPONSE_BODY],
                "{name}"
            );
            let salts = std::fs::read(scratch.join("00000000000000000000.receipt.salts")).expect("salts");
            assert_eq!(salts.len(), 2 * reseetz_receipt::SALT_LEN, "{name}");
            assert_eq!(
                receipt.check_disclosed(0, reseetz_receipt::PART_KIND_REQUEST_BODY, &sidecar_salt(&salts, 0), &request_body),
                Ok(()),
                "{name}: whole request body discloses"
            );
            assert_eq!(
                receipt.check_disclosed(1, reseetz_receipt::PART_KIND_RESPONSE_BODY, &sidecar_salt(&salts, 1), &response_body),
                Ok(()),
                "{name}: whole response body discloses"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn from_user_key_signs_with_the_keys_public_key() {
        let scratch = reseetz_testkit::Scratch::new("sign-userkey");
        let key_path = scratch.join("key.pk8");
        let key = reseetz_tls::userkey::create(&key_path).expect("create key");
        let dir = scratch.path().join("receipts");
        let signer = ReceiptSigner::from_user_key(&key, dir.clone()).expect("signer from user key");
        let path = signer.sign_capture(&capture(), 0).expect("signs");
        let receipt = reseetz_receipt::Receipt::parse(&std::fs::read(path).expect("receipt")).expect("parses");
        assert_eq!(receipt.signer.as_slice(), key.public_key());
    }
}
