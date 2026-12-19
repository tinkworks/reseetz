//! Check receipt parsing: no input panics, and a parsed check receipt re-encodes to its input.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_receipt::check::CheckReceipt;

fuzz_target!(|input: &[u8]| {
    if let Ok(receipt) = CheckReceipt::parse(input) {
        assert_eq!(receipt.encode(), input);
    }
});
