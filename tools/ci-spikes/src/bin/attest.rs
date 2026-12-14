//! Sign and verify attestations.
//!
//!   attest keygen KEYFILE                          # writes PKCS#8, prints the public key (hex)
//!   attest sign KEYFILE KEYHEX CHECKS TOOLSHEX     # prints the signature (hex) of a pass
//!   attest verify PUBHEX SIGHEX KEYHEX CHECKS TOOLSHEX   # exit 0 if valid, 1 if not
use ci_spikes::attest::{Statement, generate, sign, verify};
use ci_spikes::key::hex;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex")).collect()
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let st = |k: &str, c: &str, t: &str| Statement { key_hex: k.into(), checks: c.into(), tools_hex: t.into(), pass: true };
    match a.first().map(String::as_str) {
        Some("keygen") => {
            let k = generate();
            std::fs::write(&a[1], &k).expect("write key");
            let (pk, _) = sign(&k, &st("", "", "")).expect("key");
            println!("{}", hex(&pk));
        }
        Some("sign") => {
            let k = std::fs::read(&a[1]).expect("read key");
            let (_, sig) = sign(&k, &st(&a[2], &a[3], &a[4])).expect("key");
            println!("{}", hex(&sig));
        }
        Some("verify") => {
            let ok = verify(&unhex(&a[1]), &st(&a[3], &a[4], &a[5]), &unhex(&a[2]));
            println!("{}", if ok { "valid" } else { "INVALID" });
            std::process::exit(i32::from(!ok));
        }
        _ => {
            eprintln!("usage: attest keygen|sign|verify ...");
            std::process::exit(2);
        }
    }
}
