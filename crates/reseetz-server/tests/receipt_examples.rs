//! The worked receipts in `docs/receipt-examples/` (#6): each file is present, is well formed under
//! the canonical encoding of `docs/receipt.md`, verifies, and is exactly the bytes the spec's rules
//! give for the inputs below. This is a test oracle written from the spec, not the receipt library
//! (#7): a strict decoder for the CBOR subset, the commitment and the signature check.

use reseetz_server::capture::Capture;
use ring::digest::{SHA256, digest};
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use std::path::PathBuf;
use std::time::Duration;

const MAX_RECEIPT_BYTES: usize = 262_144;
const MAX_PARTS: usize = 4096;
/// Arrays and maps inside one another, the item's own container included.
const MAX_NESTING: u8 = 4;
const MAX_METHOD: usize = 16;
const MAX_PATH: usize = 2048;
const PART_DOMAIN: &[u8] = b"reseetz-part-v1\0";
const RECEIPT_DOMAIN: &[u8] = b"reseetz-receipt\0";

/// The subset of CBOR a receipt uses: unsigned integers, byte and text strings, arrays, and maps
/// whose keys are unsigned integers.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Uint(u64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Item>),
    Map(Vec<(u64, Item)>),
}

type Fail<T> = Result<T, String>;

// ---- encoder: RFC 8949 section 4.2 core deterministic encoding, restricted to the subset ----

fn head(major: u8, n: u64, out: &mut Vec<u8>) {
    let m = major << 5;
    if let Ok(b) = u8::try_from(n) {
        if b < 24 {
            out.push(m | b);
        } else {
            out.extend([m | 0x18, b]);
        }
    } else if let Ok(v) = u16::try_from(n) {
        out.push(m | 0x19);
        out.extend(v.to_be_bytes());
    } else if let Ok(v) = u32::try_from(n) {
        out.push(m | 0x1a);
        out.extend(v.to_be_bytes());
    } else {
        out.push(m | 0x1b);
        out.extend(n.to_be_bytes());
    }
}

fn len64(n: usize) -> u64 {
    u64::try_from(n).expect("usize fits u64")
}

fn encode(item: &Item, out: &mut Vec<u8>) {
    match item {
        Item::Uint(n) => head(0, *n, out),
        Item::Bytes(b) => {
            head(2, len64(b.len()), out);
            out.extend(b);
        }
        Item::Text(t) => {
            head(3, len64(t.len()), out);
            out.extend(t.as_bytes());
        }
        Item::Array(a) => {
            head(4, len64(a.len()), out);
            for i in a {
                encode(i, out);
            }
        }
        Item::Map(m) => {
            head(5, len64(m.len()), out);
            for (k, v) in m {
                head(0, *k, out);
                encode(v, out);
            }
        }
    }
}

fn to_bytes(item: &Item) -> Vec<u8> {
    let mut out = Vec::new();
    encode(item, &mut out);
    out
}

// ---- decoder: rejects everything the spec says to reject at the encoding level ----

struct Reader<'a> {
    rest: &'a [u8],
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Fail<&[u8]> {
        let (head, tail) = self.rest.split_at_checked(n).ok_or("truncated")?;
        self.rest = tail;
        Ok(head)
    }

    /// An item head: the major type and its argument, which must be in its shortest form.
    fn head(&mut self) -> Fail<(u8, u64)> {
        let first = *self.take(1)?.first().ok_or("truncated")?;
        let (major, info) = (first >> 5, first & 31);
        let (n, min) = match info {
            0..=23 => (u64::from(info), 0),
            24 => (u64::from(self.take(1)?[0]), 24),
            25 => (u64::from(u16::from_be_bytes(self.take(2)?.try_into().map_err(|_| "len")?)), 256),
            26 => (u64::from(u32::from_be_bytes(self.take(4)?.try_into().map_err(|_| "len")?)), 65_536),
            27 => (u64::from_be_bytes(self.take(8)?.try_into().map_err(|_| "len")?), 4_294_967_296),
            _ => return Err("indefinite length or reserved argument".into()),
        };
        if n < min {
            return Err("integer not in its shortest form".into());
        }
        Ok((major, n))
    }

    /// `containers` is how many arrays and maps enclose this item.
    fn item(&mut self, containers: u8) -> Fail<Item> {
        let (major, n) = self.head()?;
        if matches!(major, 4 | 5) && containers >= MAX_NESTING {
            return Err("nested too deep".into());
        }
        let size = || usize::try_from(n).map_err(|_| "length".to_string());
        match major {
            0 => Ok(Item::Uint(n)),
            2 => Ok(Item::Bytes(self.take(size()?)?.to_vec())),
            3 => Ok(Item::Text(String::from_utf8(self.take(size()?)?.to_vec()).map_err(|_| "text is not UTF-8")?)),
            4 => {
                let mut items = Vec::new();
                for _ in 0..n {
                    items.push(self.item(containers + 1)?);
                }
                Ok(Item::Array(items))
            }
            5 => {
                let mut entries: Vec<(u64, Item)> = Vec::new();
                for _ in 0..n {
                    let (kmajor, key) = self.head()?;
                    if kmajor != 0 {
                        return Err("map key is not an unsigned integer".into());
                    }
                    if entries.last().is_some_and(|(prev, _)| *prev >= key) {
                        return Err("map keys repeat or are out of order".into());
                    }
                    entries.push((key, self.item(containers + 1)?));
                }
                Ok(Item::Map(entries))
            }
            _ => Err("negative integer, tag, float or simple value".into()),
        }
    }
}

/// Exactly one item, nothing after it.
fn decode(bytes: &[u8]) -> Fail<Item> {
    let mut r = Reader { rest: bytes };
    let item = r.item(0)?;
    if r.rest.is_empty() { Ok(item) } else { Err("bytes after the item".into()) }
}

// ---- the receipt ----

/// The fields of a map in key order, each required to be exactly `keys`.
fn fields<'a>(item: &'a Item, keys: &[u64]) -> Fail<Vec<&'a Item>> {
    let Item::Map(entries) = item else { return Err("not a map".into()) };
    if entries.iter().map(|(k, _)| *k).ne(keys.iter().copied()) {
        return Err("missing or unknown field".into());
    }
    Ok(entries.iter().map(|(_, v)| v).collect())
}

fn uint(item: &Item) -> Fail<u64> {
    if let Item::Uint(n) = item { Ok(*n) } else { Err("not an unsigned integer".into()) }
}

fn bytes_of(item: &Item, len: usize) -> Fail<&[u8]> {
    match item {
        Item::Bytes(b) if b.len() == len => Ok(b),
        _ => Err("not a byte string of the right length".into()),
    }
}

fn text_of(item: &Item) -> Fail<&str> {
    if let Item::Text(t) = item { Ok(t) } else { Err("not text".into()) }
}

/// What the verifier learns from a receipt that passes every rule of the spec.
#[derive(Debug)]
struct Verified {
    method: String,
    path: String,
    status: u64,
    flags: u64,
    commitments: Vec<(u64, [u8; 32])>,
}

// The field rules, shared by the verifier and by the writer's check of a capture (the spec's
// "Captures the format cannot encode": the writer applies the verifier's predicates).

fn check_method(method: &str) -> Fail<()> {
    if (1..=MAX_METHOD).contains(&method.len()) && method.bytes().all(|b| b.is_ascii_uppercase()) {
        Ok(())
    } else {
        Err("bad method".into())
    }
}

fn check_path(path: &str) -> Fail<()> {
    let printable = path.bytes().all(|b| b.is_ascii_graphic() && b != b'?' && b != b'#');
    if (1..=MAX_PATH).contains(&path.len()) && path.starts_with('/') && printable { Ok(()) } else { Err("bad path".into()) }
}

fn check_status(status: u64) -> Fail<()> {
    if (100..=599).contains(&status) { Ok(()) } else { Err("bad status".into()) }
}

/// The writer's gate: no receipt for a capture the format cannot encode. Returns the reason.
fn encodable(capture: &Capture) -> Fail<()> {
    check_method(&capture.method).map_err(|_| "method")?;
    check_path(&capture.path).map_err(|_| "path")?;
    check_status(u64::from(capture.status)).map_err(|_| "status")?;
    for d in [capture.started, capture.elapsed] {
        u64::try_from(d.as_nanos()).map_err(|_| "time")?;
    }
    Ok(())
}

fn verify(bytes: &[u8]) -> Fail<Verified> {
    if bytes.len() > MAX_RECEIPT_BYTES {
        return Err("receipt too large".into());
    }
    let envelope = decode(bytes)?;
    let [version, body, signer, signature] = fields(&envelope, &[1, 2, 3, 4])?[..] else { unreachable!() };
    if uint(version)? != 1 {
        return Err("unknown version".into());
    }
    let Item::Bytes(body) = body else { return Err("body is not a byte string".into()) };
    let mut message = RECEIPT_DOMAIN.to_vec();
    encode(&Item::Uint(1), &mut message);
    message.extend(body);
    UnparsedPublicKey::new(&ED25519, bytes_of(signer, 32)?)
        .verify(&message, bytes_of(signature, 64)?)
        .map_err(|_| "signature does not verify")?;

    let body = decode(body)?;
    let [capture, split, parts] = fields(&body, &[1, 2, 3])?[..] else { unreachable!() };
    let [method, path, status, started, elapsed, flags] = fields(capture, &[1, 2, 3, 4, 5, 6])?[..] else { unreachable!() };
    let (method, path) = (text_of(method)?, text_of(path)?);
    check_method(method)?;
    check_path(path)?;
    let status = uint(status)?;
    check_status(status)?;
    uint(started)?;
    uint(elapsed)?;
    let flags = uint(flags)?;
    if flags > 1 {
        return Err("unknown flag".into());
    }
    if uint(split)? != 0 {
        return Err("unknown split".into());
    }
    let Item::Array(parts) = parts else { return Err("parts is not an array".into()) };
    if parts.len() > MAX_PARTS {
        return Err("too many parts".into());
    }
    let mut commitments = Vec::new();
    for part in parts {
        let [kind, commitment] = fields(part, &[1, 2])?[..] else { unreachable!() };
        let commitment: [u8; 32] = bytes_of(commitment, 32)?.try_into().map_err(|_| "len")?;
        commitments.push((uint(kind)?, commitment));
    }
    if commitments.iter().map(|(k, _)| *k).ne([1, 2]) {
        return Err("split 0 holds exactly a request body part and a response body part (kinds 1 then 2)".into());
    }
    Ok(Verified { method: method.into(), path: path.into(), status, flags, commitments })
}

/// `SHA-256("reseetz-part-v1\0" || cbor([kind, index, salt, content]))`.
fn commitment(kind: u64, index: u64, salt: &[u8; 32], content: &[u8]) -> [u8; 32] {
    let mut input = PART_DOMAIN.to_vec();
    encode(&Item::Array(vec![Item::Uint(kind), Item::Uint(index), Item::Bytes(salt.to_vec()), Item::Bytes(content.to_vec())]), &mut input);
    digest(&SHA256, &input).as_ref().try_into().expect("SHA-256 is 32 bytes")
}

/// A fake key: the seed is public and worthless.
fn key(seed: u8) -> Ed25519KeyPair {
    Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).expect("32-byte seed")
}

fn nanos(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).expect("fits in 64 bits")
}

/// Builds a receipt for a capture, with one salt per body.
fn build(key: &Ed25519KeyPair, capture: &Capture, salts: [&[u8; 32]; 2]) -> Fail<Vec<u8>> {
    encodable(capture)?;
    let part = |kind: u64, salt: &[u8; 32], content: &[u8]| {
        Item::Map(vec![(1, Item::Uint(kind)), (2, Item::Bytes(commitment(kind, kind - 1, salt, content).to_vec()))])
    };
    let body = Item::Map(vec![
        (
            1,
            Item::Map(vec![
                (1, Item::Text(capture.method.clone())),
                (2, Item::Text(capture.path.clone())),
                (3, Item::Uint(u64::from(capture.status))),
                (4, Item::Uint(nanos(capture.started))),
                (5, Item::Uint(nanos(capture.elapsed))),
                (6, Item::Uint(u64::from(capture.truncated))),
            ]),
        ),
        (2, Item::Uint(0)),
        (3, Item::Array(vec![part(1, salts[0], &capture.request_body), part(2, salts[1], &capture.response_body)])),
    ]);
    Ok(sign(key, &body, 1))
}

/// A receipt envelope around `body`, signed by `key` under `version`, whatever the body holds.
fn sign(key: &Ed25519KeyPair, body: &Item, version: u64) -> Vec<u8> {
    let body = to_bytes(body);
    let mut message = RECEIPT_DOMAIN.to_vec();
    encode(&Item::Uint(version), &mut message);
    message.extend(&body);
    to_bytes(&Item::Map(vec![
        (1, Item::Uint(version)),
        (2, Item::Bytes(body)),
        (3, Item::Bytes(key.public_key().as_ref().to_vec())),
        (4, Item::Bytes(key.sign(&message).as_ref().to_vec())),
    ]))
}

/// A body with the given capture fields, split and part kinds (each part's commitment is a dummy).
fn body_with(method: &str, path: &str, status: u64, flags: u64, split: u64, kinds: &[u64], extra_field: bool) -> Item {
    let mut cap = vec![
        (1, Item::Text(method.into())),
        (2, Item::Text(path.into())),
        (3, Item::Uint(status)),
        (4, Item::Uint(0)),
        (5, Item::Uint(0)),
        (6, Item::Uint(flags)),
    ];
    if extra_field {
        cap.push((7, Item::Uint(0)));
    }
    let part = |kind: u64| Item::Map(vec![(1, Item::Uint(kind)), (2, Item::Bytes(vec![0; 32]))]);
    Item::Map(vec![(1, Item::Map(cap)), (2, Item::Uint(split)), (3, Item::Array(kinds.iter().map(|k| part(*k)).collect()))])
}

/// A well-formed body that differs from a valid one in nothing the test names.
fn good_body() -> Item {
    body_with("POST", "/v1/messages", 200, 0, 0, &[1, 2], false)
}

struct Example {
    file: &'static str,
    key: Ed25519KeyPair,
    capture: Capture,
    salts: [[u8; 32]; 2],
}

fn examples() -> Vec<Example> {
    vec![
        Example {
            file: "complete-exchange.hex",
            key: key(1),
            capture: Capture {
                method: "POST".into(),
                path: "/v1/messages".into(),
                request_body: br#"{"model":"claude-sonnet-5-5","max_tokens":16,"messages":[{"role":"user","content":"Say hi."}]}"#
                    .to_vec(),
                response_body: br#"{"id":"msg_01","type":"message","role":"assistant","content":[{"type":"text","text":"Hi."}],"stop_reason":"end_turn"}"#
                    .to_vec(),
                status: 200,
                started: Duration::new(1_780_000_000, 250_000_000),
                elapsed: Duration::from_millis(1_250),
                truncated: false,
            },
            salts: [[0x11; 32], [0x22; 32]],
        },
        Example {
            file: "truncated-exchange.hex",
            key: key(2),
            capture: Capture {
                method: "POST".into(),
                path: "/v1/messages".into(),
                request_body: br#"{"model":"claude-sonnet-5-5","max_tokens":16,"stream":true,"messages":[]}"#.to_vec(),
                response_body: b"event: message_start\ndata: {\"type\":\"message_start\"".to_vec(),
                status: 200,
                started: Duration::new(1_780_000_100, 0),
                elapsed: Duration::from_secs(40),
                truncated: true,
            },
            salts: [[0x33; 32], [0x44; 32]],
        },
    ]
}

fn read_hex(file: &str) -> Vec<u8> {
    let dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from).expect("cargo sets CARGO_MANIFEST_DIR");
    let path = dir.join("../../docs/receipt-examples").join(file);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let text = text.strip_suffix('\n').unwrap_or(&text);
    assert!(
        text.len().is_multiple_of(2) && text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{file}: one line of lowercase hex"
    );
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex")).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn each_example_is_present_well_formed_and_verifies() {
    for ex in examples() {
        let bytes = read_hex(ex.file);
        let v = verify(&bytes).unwrap_or_else(|e| panic!("{}: {e}", ex.file));
        assert_eq!((v.method.as_str(), v.path.as_str()), (ex.capture.method.as_str(), ex.capture.path.as_str()));
        assert_eq!(v.status, u64::from(ex.capture.status));
        assert_eq!(v.flags, u64::from(ex.capture.truncated));
    }
}

#[test]
fn each_example_is_the_one_encoding_of_its_capture() {
    for ex in examples() {
        let built = build(&ex.key, &ex.capture, [&ex.salts[0], &ex.salts[1]]).expect("encodable");
        assert_eq!(hex(&built), hex(&read_hex(ex.file)), "{}: regenerate it from the inputs in this test", ex.file);
    }
}

#[test]
fn a_disclosed_part_matches_its_commitment_and_a_changed_one_does_not() {
    for ex in examples() {
        let v = verify(&read_hex(ex.file)).expect("verifies");
        let (kind, committed) = v.commitments[0];
        assert_eq!(commitment(kind, 0, &ex.salts[0], &ex.capture.request_body), committed);
        assert_ne!(commitment(kind, 0, &ex.salts[0], b"changed"), committed);
        assert_ne!(commitment(kind, 0, &ex.salts[1], &ex.capture.request_body), committed);
        assert_ne!(commitment(kind, 1, &ex.salts[0], &ex.capture.request_body), committed);
    }
}

#[test]
fn a_receipt_that_is_not_exactly_the_example_is_rejected() {
    let good = read_hex("complete-exchange.hex");
    // Every single-byte change fails: a signed byte breaks the signature, an envelope byte breaks
    // the encoding or a length, and the signer's key breaks the signature.
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 0x01;
        assert!(verify(&bad).is_err(), "flipping a bit of byte {i} was accepted");
    }
    let mut trailing = good.clone();
    trailing.push(0);
    assert!(verify(&trailing).is_err());
    assert!(verify(&good[..good.len() - 1]).is_err());
    assert!(verify(&[]).is_err());
}

#[test]
fn rejections_the_spec_lists_for_the_encoding() {
    for (name, bytes) in [
        ("non-shortest integer", vec![0x18, 0x01]),
        ("indefinite array", vec![0x9f, 0xff]),
        ("tag", vec![0xc0, 0x00]),
        ("float", vec![0xf9, 0x00, 0x00]),
        ("simple value", vec![0xf5]),
        ("negative integer", vec![0x20]),
        ("text map key", vec![0xa1, 0x61, 0x61, 0x00]),
        ("duplicate map key", vec![0xa2, 0x01, 0x00, 0x01, 0x00]),
        ("unsorted map keys", vec![0xa2, 0x02, 0x00, 0x01, 0x00]),
        ("invalid UTF-8", vec![0x61, 0xff]),
        ("nested too deep", vec![0x81, 0x81, 0x81, 0x81, 0x81, 0x80]),
    ] {
        assert!(decode(&bytes).is_err(), "{name} was accepted");
    }
}

#[test]
fn rejections_the_spec_lists_for_the_fields() {
    let k = key(1);
    let signed = |body: Item, version: u64| sign(&k, &body, version);
    assert!(verify(&signed(good_body(), 1)).is_ok(), "the harness itself builds a valid receipt");
    assert!(verify(&signed(good_body(), 2)).is_err(), "unknown version");
    assert!(verify(&signed(good_body(), 0)).is_err(), "version 0");
    assert!(verify(&signed(body_with("POST", "/v1/messages", 99, 0, 0, &[1, 2], false), 1)).is_err(), "status below 100");
    assert!(verify(&signed(body_with("POST", "/v1/messages", 600, 0, 0, &[1, 2], false), 1)).is_err(), "status above 599");
    assert!(verify(&signed(body_with("POST", "/v1/messages", 200, 2, 0, &[1, 2], false), 1)).is_err(), "unknown flag");
    assert!(verify(&signed(body_with("POST", "/v1/messages", 200, 0, 1, &[1, 2], false), 1)).is_err(), "unknown split");
    assert!(verify(&signed(body_with("POST", "/v1/messages", 200, 0, 0, &[1, 2], true), 1)).is_err(), "unknown field, even signed");
}

fn rejected_for(bytes: &[u8], reason: &str) {
    let err = verify(bytes).expect_err("must be rejected");
    assert!(err.contains(reason), "rejected, but for `{err}` and not `{reason}`");
}

#[test]
fn a_receipt_over_the_size_limit_is_rejected_for_its_size() {
    rejected_for(&vec![0; MAX_RECEIPT_BYTES + 1], "too large");
    // At the limit the size rule no longer applies: it fails later, on the encoding.
    assert!(!verify(&vec![0; MAX_RECEIPT_BYTES]).expect_err("zeros are not a receipt").contains("too large"));
}

#[test]
fn a_signed_body_with_too_many_parts_is_rejected() {
    let k = key(1);
    let kinds = |n: usize| (0..n).map(|i| if i % 2 == 0 { 1 } else { 2 }).collect::<Vec<u64>>();
    let at_limit = sign(&k, &body_with("POST", "/v1/messages", 200, 0, 0, &kinds(MAX_PARTS), false), 1);
    assert!(at_limit.len() <= MAX_RECEIPT_BYTES, "4096 parts fit the receipt limit");
    // 4096 parts is within the count limit, so it fails only on split 0 needing exactly two.
    rejected_for(&at_limit, "split 0 holds exactly");
    let over = sign(&k, &body_with("POST", "/v1/messages", 200, 0, 0, &kinds(MAX_PARTS + 1), false), 1);
    assert!(over.len() <= MAX_RECEIPT_BYTES, "the count, not the size, is what fails");
    rejected_for(&over, "too many parts");
    for n in [0, 1, 3] {
        rejected_for(&sign(&k, &body_with("POST", "/v1/messages", 200, 0, 0, &kinds(n), false), 1), "split 0 holds exactly");
    }
}

#[test]
fn a_signed_body_with_a_bad_method_is_rejected() {
    let k = key(1);
    let long = "A".repeat(MAX_METHOD + 1);
    for method in ["", "post", "Post", "M-SEARCH", "GE T", "GÉT", long.as_str()] {
        rejected_for(&sign(&k, &body_with(method, "/v1/messages", 200, 0, 0, &[1, 2], false), 1), "bad method");
    }
    let longest = "A".repeat(MAX_METHOD);
    assert!(verify(&sign(&k, &body_with(&longest, "/v1/messages", 200, 0, 0, &[1, 2], false), 1)).is_ok());
}

#[test]
fn a_signed_body_with_a_bad_path_is_rejected() {
    let k = key(1);
    let long = format!("/{}", "a".repeat(MAX_PATH));
    for path in ["", "*", "v1/messages", "/v1/messages?x=1", "/v1/messages#top", "/v1 /messages", "/v1/é", "/v1/\n", long.as_str()] {
        rejected_for(&sign(&k, &body_with("POST", path, 200, 0, 0, &[1, 2], false), 1), "bad path");
    }
    let longest = format!("/{}", "a".repeat(MAX_PATH - 1));
    assert!(verify(&sign(&k, &body_with("POST", &longest, 200, 0, 0, &[1, 2], false), 1)).is_ok());
}

#[test]
fn a_signed_body_with_an_unknown_or_misplaced_kind_is_rejected() {
    let k = key(1);
    // 0 and 8 are outside 1..=7; 3 to 7 are reserved for #16; 2 then 1 and repeats are misplaced.
    for kinds in [[0, 2], [1, 0], [1, 8], [3, 2], [1, 7], [2, 1], [1, 1], [2, 2]] {
        let bytes = sign(&k, &body_with("POST", "/v1/messages", 200, 0, 0, &kinds, false), 1);
        rejected_for(&bytes, "split 0 holds exactly");
    }
}

#[test]
fn nesting_is_at_most_four_containers() {
    let nest = |n: usize| {
        let mut bytes = vec![0x81; n - 1];
        bytes.push(0x80);
        bytes
    };
    assert!(decode(&nest(4)).is_ok(), "4 containers inside each other");
    assert!(decode(&nest(5)).is_err(), "5 containers inside each other");
    // A map counts as a container too, and so does an empty one.
    assert!(decode(&[0x81, 0x81, 0x81, 0xa0]).is_ok());
    assert!(decode(&[0x81, 0x81, 0x81, 0xa1, 0x00, 0x00]).is_ok(), "the 4th container holds only an integer");
    assert!(decode(&[0x81, 0x81, 0x81, 0xa1, 0x00, 0x80]).is_err(), "the 5th container is inside the 4th");
    assert!(decode(&[0x81, 0x81, 0x81, 0x81, 0x80]).is_err());
}

#[test]
fn captures_the_format_cannot_encode_get_no_receipt() {
    use http::{Method, StatusCode, Uri};
    let k = key(1);
    let salt = [0x55; 32];
    let cap = |method: &Method, uri: &Uri, status: StatusCode| Capture {
        method: method.as_str().to_string(),
        path: uri.path().to_string(),
        request_body: vec![],
        response_body: vec![],
        status: status.as_u16(),
        started: Duration::from_secs(1),
        elapsed: Duration::from_secs(1),
        truncated: false,
    };
    let ok = |m: &Method, u: &str, s: u16| {
        let uri: Uri = u.parse().expect("uri");
        build(&k, &cap(m, &uri, StatusCode::from_u16(s).expect("status")), [&salt, &salt])
    };
    // What `http` accepts and the proxy would forward, and the reason the writer gives.
    assert!(ok(&Method::POST, "/v1/messages?key=secret", 200).is_ok(), "the query is already gone");
    assert!(ok(&Method::from_bytes(b"post").expect("method"), "/v1/messages", 200).is_err_and(|e| e == "method"));
    assert!(ok(&Method::from_bytes(b"M-SEARCH").expect("method"), "/v1/messages", 200).is_err_and(|e| e == "method"));
    assert!(ok(&Method::OPTIONS, "*", 200).is_err_and(|e| e == "path"));
    assert!(ok(&Method::POST, &format!("/{}", "a".repeat(MAX_PATH)), 200).is_err_and(|e| e == "path"));
    assert!(ok(&Method::POST, "/v1/messages", 999).is_err_and(|e| e == "status"));
    assert!(ok(&Method::POST, "/v1/messages", 100).is_ok());
    let mut late = cap(&Method::POST, &"/v1/messages".parse().expect("uri"), StatusCode::OK);
    late.elapsed = Duration::MAX;
    assert!(build(&k, &late, [&salt, &salt]).is_err_and(|e| e == "time"));
}

#[test]
fn a_capture_no_response_came_for_gets_no_receipt() {
    // A cut request the provider never answered (#58) is captured with status `NO_RESPONSE`, which
    // is not an HTTP status: the writer refuses it, with the reason `status`, and signs nothing.
    let cut = Capture {
        method: "POST".into(),
        path: "/v1/messages".into(),
        request_body: b"{\"model\":".to_vec(),
        response_body: vec![],
        status: reseetz_server::capture::NO_RESPONSE,
        started: Duration::from_secs(1),
        elapsed: Duration::from_secs(1),
        truncated: true,
    };
    assert_eq!(cut.status, 0);
    assert_eq!(encodable(&cut).err().as_deref(), Some("status"));
    assert_eq!(build(&key(1), &cut, [&[0x55; 32], &[0x55; 32]]).err().as_deref(), Some("status"));
}
