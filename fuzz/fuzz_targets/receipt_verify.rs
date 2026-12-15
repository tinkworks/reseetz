//! Receipt verification: no input panics, and a duplicated receipt is never a valid chain.
#![no_main]

use libfuzzer_sys::fuzz_target;
use reseetz_receipt::{Receipt, SALT_LEN, verify_chain};

fuzz_target!(|input: &[u8]| {
    let _ = verify_chain(&[]);
    if let Ok(receipt) = Receipt::parse(input) {
        let single = verify_chain(std::slice::from_ref(&receipt));
        let doubled = verify_chain(&[receipt.clone(), receipt.clone()]);
        assert!(!doubled.is_valid(), "a receipt duplicated in a run can never be a valid chain");
        assert_eq!(single.is_valid(), single.problems.is_empty());
        let salt = [input.first().copied().unwrap_or(0); SALT_LEN];
        let content = &input[..input.len().min(64)];
        for (i, part) in receipt.body.parts.iter().enumerate() {
            let _ = receipt.check_disclosed(i, part.kind, &salt, content);
        }
    }
});
