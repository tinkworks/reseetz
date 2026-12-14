//! The signer allowlist (`ci/attest-signers.txt`): one `<64 hex public key> <name>` per line,
//! `#` comments and blank lines allowed. A key may appear once.

use crate::{Error, unhex};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Signers(Vec<([u8; 32], String)>);

impl Signers {
    pub fn parse(text: &str) -> Result<Self, Error> {
        let mut out: Vec<([u8; 32], String)> = Vec::new();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let bad = |what: &str| Error::Parse { line: i + 1, what: what.to_owned() };
            let (key, name) = line.split_once(' ').ok_or_else(|| bad("want `<public key hex> <name>`"))?;
            let key = unhex::<32>(key).ok_or_else(|| bad("public key: want 64 lowercase hex digits"))?;
            let name = name.trim();
            if name.is_empty() {
                return Err(bad("missing name"));
            }
            if out.iter().any(|(k, _)| *k == key) {
                return Err(bad("this key is already listed"));
            }
            out.push((key, name.to_owned()));
        }
        Ok(Self(out))
    }

    /// The name listed for `public`, if it is listed.
    pub fn name_of(&self, public: &[u8]) -> Option<&str> {
        self.0.iter().find(|(k, _)| k.as_slice() == public).map(|(_, n)| n.as_str())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_keys_names_and_comments() {
        let a = "ab".repeat(32);
        let s = Signers::parse(&format!("# who may sign\n\n{a} Ada L (laptop)\n")).expect("must succeed");
        assert_eq!(s.name_of(&[0xab; 32]), Some("Ada L (laptop)"));
        assert_eq!(s.name_of(&[0xcd; 32]), None);
        assert!(Signers::parse("# none yet\n").expect("must succeed").is_empty());
    }

    #[test]
    fn rejects_bad_lines() {
        let a = "ab".repeat(32);
        assert!(Signers::parse(&a).is_err(), "no name");
        assert!(Signers::parse(&format!("{a} x\n{a} y\n")).is_err(), "a key twice");
        assert!(Signers::parse(&format!("{} x", "AB".repeat(32))).is_err(), "uppercase");
        assert!(Signers::parse("abcd x").is_err(), "short key");
    }
}
