//! The signed statement and the stored attestation, as text: one field per line, so a person can
//! read one with `git show refs/attest/<commit>:attestation`.
//!
//! ```text
//! reseetz-attest v1
//! key <64 hex: tree key>
//! checks fmt,clippy,test
//! tools <64 hex: tools hash>
//! result pass
//! signer <64 hex: Ed25519 public key>
//! signature <128 hex>
//! ```
//!
//! The first five lines are the signed bytes. Parsing is strict: every line in this order, nothing
//! else, lowercase hex, check names from `[a-z0-9-]`, no repeats.

use crate::{Error, hex, unhex};

const MAGIC: &str = "reseetz-attest v1";

/// What the gate signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    /// The tree key ([`crate::tree_key`]) of the commit the checks ran on.
    pub key: [u8; 32],
    /// The checks that ran, in run order.
    pub checks: Vec<String>,
    /// [`crate::tools_hash`] of that commit.
    pub tools: [u8; 32],
    /// Whether every check passed.
    pub pass: bool,
}

impl Statement {
    /// The signed bytes.
    pub fn to_bytes(&self) -> Vec<u8> {
        format!(
            "{MAGIC}\nkey {}\nchecks {}\ntools {}\nresult {}\n",
            hex(&self.key),
            self.checks.join(","),
            hex(&self.tools),
            if self.pass { "pass" } else { "fail" }
        )
        .into_bytes()
    }
}

/// A statement with its signer's public key and signature: what `refs/attest/<commit>` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attestation {
    pub statement: Statement,
    /// Ed25519 public key, 32 bytes.
    pub signer: Vec<u8>,
    /// Ed25519 signature of [`Statement::to_bytes`], 64 bytes.
    pub signature: Vec<u8>,
}

impl Attestation {
    pub fn render(&self) -> String {
        let mut s = String::from_utf8(self.statement.to_bytes()).unwrap_or_default();
        s += &format!("signer {}\nsignature {}\n", hex(&self.signer), hex(&self.signature));
        s
    }

    /// Parses [`Attestation::render`]'s output; anything else is an error naming the line.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let Some(body) = text.strip_suffix('\n') else {
            return Err(err(0, "missing final newline"));
        };
        let lines: Vec<&str> = body.split('\n').collect();
        if lines.len() != 7 {
            return Err(err(0, &format!("want 7 lines, got {}", lines.len())));
        }
        if lines[0] != MAGIC {
            return Err(err(1, "not an reseetz-attest v1 attestation"));
        }
        let key = field(&lines, 1, "key").and_then(|v| unhex::<32>(v).ok_or_else(|| err(2, "key: want 64 lowercase hex digits")))?;
        let checks = parse_checks(field(&lines, 2, "checks")?).map_err(|what| err(3, &what))?;
        let tools = field(&lines, 3, "tools").and_then(|v| unhex::<32>(v).ok_or_else(|| err(4, "tools: want 64 lowercase hex digits")))?;
        let pass = match field(&lines, 4, "result")? {
            "pass" => true,
            "fail" => false,
            _ => return Err(err(5, "result: want pass or fail")),
        };
        let signer =
            field(&lines, 5, "signer").and_then(|v| unhex::<32>(v).ok_or_else(|| err(6, "signer: want 64 lowercase hex digits")))?;
        let signature =
            field(&lines, 6, "signature").and_then(|v| unhex::<64>(v).ok_or_else(|| err(7, "signature: want 128 lowercase hex digits")))?;
        Ok(Self { statement: Statement { key, checks, tools, pass }, signer: signer.to_vec(), signature: signature.to_vec() })
    }
}

/// Parses `fmt,clippy,test`: at least one name, each from `[a-z0-9-]`, no repeats.
pub fn parse_checks(list: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for name in list.split(',') {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return Err(format!("checks: bad name {name:?}"));
        }
        if out.iter().any(|c| c == name) {
            return Err(format!("checks: {name} twice"));
        }
        out.push(name.to_owned());
    }
    Ok(out)
}

fn field<'a>(lines: &[&'a str], i: usize, name: &str) -> Result<&'a str, Error> {
    lines[i].strip_prefix(name).and_then(|r| r.strip_prefix(' ')).ok_or_else(|| err(i + 1, &format!("want `{name} ...`")))
}

fn err(line: usize, what: &str) -> Error {
    Error::Parse { line, what: what.to_owned() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Attestation {
        Attestation {
            statement: Statement { key: [1; 32], checks: vec!["fmt".into(), "desktop-test".into()], tools: [2; 32], pass: true },
            signer: vec![3; 32],
            signature: vec![4; 64],
        }
    }

    #[test]
    fn renders_one_field_per_line() {
        let text = sample().render();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "reseetz-attest v1");
        assert_eq!(lines[2], "checks fmt,desktop-test");
        assert_eq!(lines[4], "result pass");
        assert_eq!(Attestation::parse(&text).expect("must succeed"), sample());
    }

    #[test]
    fn rejects_malformed_attestations() {
        let good = sample().render();
        for (bad, why) in [
            (good.trim_end().to_owned(), "no final newline"),
            (good.replace("v1", "v2"), "another version"),
            (good.replace("result pass", "result ok"), "unknown result"),
            (good.replace("checks fmt,desktop-test", "checks fmt,fmt"), "a repeated check"),
            (good.replace("checks fmt,desktop-test", "checks "), "no checks"),
            (good.replace("checks fmt,desktop-test", "checks Fmt"), "an uppercase check"),
            (good.replace("key 01", "key 0g"), "a bad hex digit"),
            (good.replace("key 01", "key 1"), "a short key"),
            (good.replace("signer ", "signer  "), "a doubled space"),
            (format!("{good}extra\n"), "a trailing line"),
            (good.replacen("tools", "tool", 1), "a renamed field"),
        ] {
            assert!(Attestation::parse(&bad).is_err(), "{why} must not parse:\n{bad}");
        }
    }

    /// Property tests (tear-pbt). A failure prints a `PBT_REPLAY=tpbt2_...` line that replays it.
    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        fn names() -> Gen<Vec<String>> {
            let name = gens::frequency([
                (3, gens::constant("fmt".to_owned())),
                (3, gens::constant("clippy".to_owned())),
                (2, gens::constant("test".to_owned())),
                (1, gens::constant("desktop-test".to_owned())),
                (1, gens::constant("deny".to_owned())),
            ]);
            gens::vec(name, 1..=6)
        }

        /// Any attestation round-trips, and parse never panics on arbitrary text or on a render
        /// with one byte changed; a changed byte never parses back to the same attestation.
        #[test]
        fn round_trips_and_a_changed_byte_never_reads_back_the_same() {
            property(
                (
                    names(),
                    gens::u32_range(0..=255),
                    gens::bool(),
                    gens::u32_range(0..=10_000),
                    gens::u32_range(0..=127),
                    gens::string().max_len(200),
                ),
                |cx, (raw, fill, pass, at, byte, garbage): (Vec<String>, u32, bool, u32, u32, String)| {
                    let mut checks: Vec<String> = Vec::new();
                    for c in raw {
                        if !checks.contains(&c) {
                            checks.push(c);
                        }
                    }
                    let b = u8::try_from(fill).unwrap_or(0);
                    let att = Attestation {
                        statement: Statement { key: [b; 32], checks, tools: [b.wrapping_add(1); 32], pass },
                        signer: vec![b.wrapping_add(2); 32],
                        signature: vec![b.wrapping_add(3); 64],
                    };
                    let text = att.render();
                    prop_assert_eq!(Attestation::parse(&text).ok(), Some(att.clone()));
                    let _ = Attestation::parse(&garbage);
                    let mut bytes = text.clone().into_bytes();
                    let i = at as usize % bytes.len();
                    let new = u8::try_from(byte).unwrap_or(b'x');
                    if bytes[i] == new {
                        return;
                    }
                    bytes[i] = new;
                    if let Ok(changed) = String::from_utf8(bytes) {
                        match Attestation::parse(&changed) {
                            Ok(other) => {
                                cx.collect("changed and parsed");
                                prop_assert_ne!(other, att, "a changed byte read back as the same attestation");
                            }
                            Err(_) => cx.collect("changed and rejected"),
                        }
                    }
                },
            )
            .cover("changed and parsed", 5.0)
            .check();
        }
    }
}
