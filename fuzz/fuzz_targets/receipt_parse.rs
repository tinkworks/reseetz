//! Receipt parsing: no input panics, and a parsed receipt re-encodes and re-parses equal.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_receipt::Receipt;

fuzz_target!(|input: &[u8]| {
    if let Ok(receipt) = Receipt::parse(input) {
        let encoded = receipt.encode();
        assert_eq!(Receipt::parse(&encoded).as_ref(), Ok(&receipt));
        assert_eq!(encoded, Receipt::parse(&encoded).expect("re-parses").encode());
    }
});
