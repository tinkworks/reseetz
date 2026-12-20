//! Attachment parsing and verification: no input panics, a parsed attachment re-encodes to its
//! input byte for byte, and an attachment signed over a body made from the input verifies for
//! exactly that body and fails for any other commit.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_receipt::attach::{AttachBody, Attachment, verify};
use reseetz_receipt::{Body, COMMITMENT_LEN, Capture, PART_KIND_REQUEST_BODY, PART_KIND_RESPONSE_BODY, Part, Receipt, SIGNATURE_LEN};
use ring::signature::{Ed25519KeyPair, KeyPair};

fn sign_with(pair: &Ed25519KeyPair) -> impl FnOnce(&[u8]) -> [u8; SIGNATURE_LEN] + '_ {
    |message| pair.sign(message).as_ref().try_into().expect("64 bytes")
}

fuzz_target!(|input: &[u8]| {
    if let Ok(attachment) = Attachment::parse(input) {
        assert_eq!(attachment.encode(), input);
    }
    let (half, rest) = input.split_at(input.len() / 2);
    let _ = verify(&[half], &[rest], "acme/widgets", &[0; 20], &[[0; 32]]);

    // Random bytes almost never carry a valid signature, so also sign a body made from the input.
    let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).expect("32-byte seed");
    let key: [u8; 32] = pair.public_key().as_ref().try_into().expect("32 bytes");
    let mut commitment = [0u8; COMMITMENT_LEN];
    for (slot, byte) in commitment.iter_mut().zip(input.iter().cycle()) {
        *slot = *byte;
    }
    let body = Body {
        capture: Capture { method: "POST".into(), path: "/v1/messages".into(), status: 200, started_ns: 0, elapsed_ns: 0, flags: 0 },
        split: 0,
        parts: vec![
            Part { kind: PART_KIND_REQUEST_BODY, commitment },
            Part { kind: PART_KIND_RESPONSE_BODY, commitment },
        ],
        chain: None,
    };
    let receipt = Receipt::build(&body, key, sign_with(&pair)).expect("builds");
    let mut commit = [0u8; 20];
    for (slot, byte) in commit.iter_mut().zip(input.iter().rev().cycle()) {
        *slot = *byte;
    }
    let attach_body = AttachBody::for_receipts("acme/widgets", &commit, &[&receipt]);
    let attachment = Attachment::build(&attach_body, key, sign_with(&pair)).expect("builds").encode();
    let bytes = receipt.encode();
    let verified = verify(&[&attachment], &[&bytes], "acme/widgets", &commit, &[key]).expect("signed set verifies");
    assert_eq!(verified.receipts, vec![receipt]);
    commit[0] ^= 1;
    assert!(verify(&[&attachment], &[&bytes], "acme/widgets", &commit, &[key]).is_err());
});
