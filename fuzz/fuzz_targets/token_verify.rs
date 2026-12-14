//! HS256 token verification: no input panics, and nothing verifies under a key that never signed.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_tokens::{Hmac256, StandardClaims};

fuzz_target!(|input: &str| {
    let signer = Hmac256::new(b"fuzz-key-that-signs-nothing");
    assert!(signer.verify::<StandardClaims>(input).is_err());
});
