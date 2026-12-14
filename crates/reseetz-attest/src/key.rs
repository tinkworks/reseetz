//! The tree key and the tools hash, both from `git ls-tree -r -z --full-tree <commit>` output.
//!
//! Every tracked file already has a content hash in git (its blob id), so nothing is read from
//! disk and the key can be recomputed from the GitHub trees API alone. The key covers every entry:
//! any change to the tree moves it.

use ring::digest::{Context, SHA256};

use crate::Error;

/// The tool pins the statement names: a toolchain or tool bump moves the tools hash.
pub const TOOL_PINS: &[&str] = &["ci/tools.txt", "rust-toolchain.toml"];

/// One entry as `git ls-tree -r` lists it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    pub mode: String,
    pub oid: String,
    pub path: String,
}

/// Parses `git ls-tree -r -z --full-tree` output: `<mode> <type> <oid>\t<path>\0` records.
/// Submodules (`commit` entries) are kept: their commit id is their content.
pub fn parse_ls_tree(out: &str) -> Result<Vec<Entry>, Error> {
    let mut entries = Vec::new();
    for (i, rec) in out.split('\0').enumerate() {
        if rec.is_empty() {
            continue;
        }
        let bad = || Error::Parse { line: i + 1, what: "not `<mode> <type> <oid>\\t<path>`".to_owned() };
        let (meta, path) = rec.split_once('\t').ok_or_else(bad)?;
        let mut it = meta.split(' ');
        let (Some(mode), Some(_kind), Some(oid), None) = (it.next(), it.next(), it.next(), it.next()) else {
            return Err(bad());
        };
        if mode.is_empty() || oid.is_empty() || path.is_empty() {
            return Err(bad());
        }
        entries.push(Entry { mode: mode.to_owned(), oid: oid.to_owned(), path: path.to_owned() });
    }
    Ok(entries)
}

/// SHA-256 over every entry, sorted by path so listing order doesn't matter. Each field is
/// length-prefixed, so no two different trees serialize to the same bytes.
pub fn tree_key(entries: &[Entry]) -> [u8; 32] {
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut h = Hasher::new("reseetz-attest key v1");
    for e in sorted {
        h.field(e.path.as_bytes());
        h.field(e.mode.as_bytes());
        h.field(e.oid.as_bytes());
    }
    h.finish()
}

/// SHA-256 over the blob ids of [`TOOL_PINS`] (an absent file hashes as empty).
pub fn tools_hash(entries: &[Entry]) -> [u8; 32] {
    let mut h = Hasher::new("reseetz-attest tools v1");
    for pin in TOOL_PINS {
        h.field(pin.as_bytes());
        h.field(entries.iter().find(|e| e.path == *pin).map_or(&b""[..], |e| e.oid.as_bytes()));
    }
    h.finish()
}

struct Hasher(Context);

impl Hasher {
    fn new(domain: &str) -> Self {
        let mut h = Self(Context::new(&SHA256));
        h.field(domain.as_bytes());
        h
    }

    fn field(&mut self, s: &[u8]) {
        self.0.update(&(s.len() as u64).to_le_bytes());
        self.0.update(s);
    }

    fn finish(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(self.0.finish().as_ref());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(path: &str, oid: &str) -> Entry {
        Entry { mode: "100644".into(), oid: oid.into(), path: path.into() }
    }

    #[test]
    fn parses_nul_separated_records_with_any_path() {
        let out = "100644 blob abc\tCargo.toml\x00100755 blob def\tscripts/x y\t\"z\".sh\x00160000 commit 123\tvendor/sub\0";
        assert_eq!(
            parse_ls_tree(out).expect("must succeed"),
            vec![
                e("Cargo.toml", "abc"),
                Entry { mode: "100755".into(), oid: "def".into(), path: "scripts/x y\t\"z\".sh".into() },
                Entry { mode: "160000".into(), oid: "123".into(), path: "vendor/sub".into() },
            ]
        );
        assert!(parse_ls_tree("100644 blob abc Cargo.toml\0").is_err(), "no tab");
        assert!(parse_ls_tree("100644 abc\tCargo.toml\0").is_err(), "no type");
    }

    #[test]
    fn the_tools_hash_moves_only_with_a_pin() {
        let base = vec![e("ci/tools.txt", "1"), e("rust-toolchain.toml", "2"), e("src/lib.rs", "3")];
        let t = tools_hash(&base);
        let mut code = base.clone();
        code[2].oid = "9".into();
        assert_eq!(tools_hash(&code), t);
        let mut bump = base.clone();
        bump[1].oid = "9".into();
        assert_ne!(tools_hash(&bump), t);
        assert_ne!(tools_hash(&base[1..]), t, "a removed pin moves it");
    }

    /// Property tests (tear-pbt). A failure prints a `PBT_REPLAY=tpbt2_...` line that replays it.
    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        fn trees() -> Gen<Vec<(String, String)>> {
            let dir = gens::frequency([
                (3, gens::constant("crates/a/src/".to_owned())),
                (2, gens::constant("docs/".to_owned())),
                (1, gens::constant(String::new())),
            ]);
            gens::vec(
                gens::tuple((dir, gens::u32_range(0..=40), gens::u32_range(0..=3))).map(|(d, n, b)| (format!("{d}f{n}"), format!("b{b}"))),
                1..=12,
            )
        }

        /// The key ignores listing order, and any change to any entry (oid, mode, path, added or
        /// removed) moves it.
        #[test]
        fn any_change_to_the_tree_moves_the_key_and_order_does_not() {
            property(
                (trees(), gens::u32_range(0..=1000), gens::u32_range(0..=3)),
                |_cx, (raw, pick, what): (Vec<(String, String)>, u32, u32)| {
                    let mut seen = std::collections::BTreeSet::new();
                    let entries: Vec<Entry> = raw.into_iter().filter(|(p, _)| seen.insert(p.clone())).map(|(p, b)| e(&p, &b)).collect();
                    let k = tree_key(&entries);
                    let mut rev = entries.clone();
                    rev.reverse();
                    prop_assert_eq!(tree_key(&rev), k, "order must not matter");
                    let i = pick as usize % entries.len();
                    let mut changed = entries.clone();
                    match what {
                        0 => changed[i].oid.push('x'),
                        1 => changed[i].mode = "100755".into(),
                        2 => changed[i].path.push('x'),
                        _ => {
                            changed.remove(i);
                        }
                    }
                    let renamed_onto_another = what == 2 && entries.iter().any(|o| o.path == changed[i].path);
                    if !renamed_onto_another {
                        prop_assert_ne!(tree_key(&changed), k, "changing {:?} ({what}) must move the key", entries[i]);
                    }
                },
            )
            .check();
        }
    }
}
