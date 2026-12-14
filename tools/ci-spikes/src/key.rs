//! Input keys. A job's verdict depends on the files it reads, the toolchain, the tools and the
//! job's own definition. In a git checkout every tracked file already has a content hash (its
//! blob id), so the key of a tree is a hash over `(mode, blob id, path)` of the files the job may
//! read, plus a few values from outside the tree (runner image, job id). Nothing is read from disk.

use ring::digest::{Context, SHA256};

/// One tracked file as `git ls-tree -r` lists it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Entry {
    pub mode: String,
    pub blob: String,
    pub path: String,
}

/// Parses `git ls-tree -r --full-tree <commit>` output: `<mode> blob <oid>\t<path>`.
/// Submodules (`commit` entries) are kept: their commit id is their content.
#[must_use]
pub fn parse_ls_tree(out: &str) -> Vec<Entry> {
    out.lines()
        .filter_map(|l| {
            let (meta, path) = l.split_once('\t')?;
            let mut it = meta.split(' ');
            let mode = it.next()?.to_owned();
            let _kind = it.next()?;
            let blob = it.next()?.to_owned();
            Some(Entry { mode, blob, path: path.to_owned() })
        })
        .collect()
}

/// Which paths a job may read. Conservative: a path is an input unless a rule says the job
/// provably never reads it (the same direction as `scripts/ci/changes.sh`: when unsure, include).
pub struct Spec {
    /// Path prefixes the job never reads.
    pub exclude_prefixes: Vec<String>,
    /// Paths that are inputs even inside an excluded prefix (tests read `docs/benchmarks.md`).
    pub include_exact: Vec<String>,
}

impl Spec {
    /// The PR `test` job: everything but docs, the web app and repo metadata, with the files the
    /// e2e tests read at run time put back.
    #[must_use]
    pub fn test_job() -> Self {
        Self {
            exclude_prefixes: ["docs/", "web/", ".claude/", ".github/ISSUE_TEMPLATE/", "tools/"].map(str::to_owned).to_vec(),
            include_exact: ["docs/benchmarks.md"].map(str::to_owned).to_vec(),
        }
    }

    #[must_use]
    pub fn is_input(&self, path: &str) -> bool {
        self.include_exact.iter().any(|p| p == path) || !self.exclude_prefixes.iter().any(|p| path.starts_with(p.as_str()))
    }
}

/// The key: SHA-256 over the job id, the out-of-tree values and every input entry, sorted by
/// path so listing order doesn't matter. Each field is length-prefixed, so no two different
/// inputs can serialize to the same bytes.
#[must_use]
pub fn key(job: &str, external: &[(&str, &str)], entries: &[Entry], spec: &Spec) -> [u8; 32] {
    let mut sel: Vec<&Entry> = entries.iter().filter(|e| spec.is_input(&e.path)).collect();
    sel.sort_by(|a, b| a.path.cmp(&b.path));
    let mut ctx = Context::new(&SHA256);
    let mut field = |s: &[u8]| {
        ctx.update(&(s.len() as u64).to_le_bytes());
        ctx.update(s);
    };
    field(b"reseetz-ci-key v1");
    field(job.as_bytes());
    let mut ext: Vec<_> = external.to_vec();
    ext.sort_unstable();
    for (k, v) in ext {
        field(k.as_bytes());
        field(v.as_bytes());
    }
    for e in sel {
        field(e.path.as_bytes());
        field(e.mode.as_bytes());
        field(e.blob.as_bytes());
    }
    let d = ctx.finish();
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(path: &str, blob: &str) -> Entry {
        Entry { mode: "100644".into(), blob: blob.into(), path: path.into() }
    }

    #[test]
    fn parses_ls_tree_lines() {
        let out = "100644 blob abc\tCargo.toml\n100755 blob def\tscripts/x y.sh\n";
        assert_eq!(
            parse_ls_tree(out),
            vec![e("Cargo.toml", "abc"), Entry { mode: "100755".into(), blob: "def".into(), path: "scripts/x y.sh".into() }]
        );
    }

    #[test]
    fn excluded_paths_do_not_move_the_key_but_inputs_do() {
        let spec = Spec::test_job();
        let base = vec![e("crates/a/src/lib.rs", "1"), e("docs/x.md", "2"), e("docs/benchmarks.md", "3")];
        let k = key("test", &[], &base, &spec);
        let mut docs = base.clone();
        docs[1].blob = "9".into();
        assert_eq!(key("test", &[], &docs, &spec), k, "docs/x.md is not an input");
        let mut bench = base.clone();
        bench[2].blob = "9".into();
        assert_ne!(key("test", &[], &bench, &spec), k, "docs/benchmarks.md is read by tests");
    }

    /// Property (tear): the key depends on every input entry and on nothing about order, and a
    /// change to any field of any input entry, an added or removed input, or a different job or
    /// external value gives a different key.
    mod props {
        use super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        fn paths() -> Gen<Vec<(String, String)>> {
            let seg = gens::frequency([
                (3, gens::constant("crates/a/src/".to_owned())),
                (2, gens::constant("docs/".to_owned())),
                (1, gens::constant(String::new())),
                (1, gens::constant("web/".to_owned())),
            ]);
            gens::vec(
                gens::tuple((seg, gens::u32_range(0..=40), gens::u32_range(0..=3))).map(|(d, n, b)| (format!("{d}f{n}"), format!("b{b}"))),
                0..=12,
            )
        }

        #[test]
        fn any_change_to_an_input_changes_the_key_and_order_does_not() {
            property(
                (paths(), gens::u32_range(0..=1000), gens::u32_range(0..=3)),
                |cx, (raw, pick, what): (Vec<(String, String)>, u32, u32)| {
                    let spec = Spec::test_job();
                    let mut seen = std::collections::BTreeSet::new();
                    let entries: Vec<Entry> = raw.into_iter().filter(|(p, _)| seen.insert(p.clone())).map(|(p, b)| e(&p, &b)).collect();
                    let k = key("test", &[("image", "ubuntu24")], &entries, &spec);
                    let mut rev = entries.clone();
                    rev.reverse();
                    prop_assert_eq!(key("test", &[("image", "ubuntu24")], &rev, &spec), k, "order must not matter");
                    prop_assert_ne!(key("lint", &[("image", "ubuntu24")], &entries, &spec), k, "job id is an input");
                    prop_assert_ne!(key("test", &[("image", "ubuntu26")], &entries, &spec), k, "runner image is an input");
                    if entries.is_empty() {
                        return;
                    }
                    let i = pick as usize % entries.len();
                    let input = spec.is_input(&entries[i].path);
                    let mut changed = entries.clone();
                    match what {
                        0 => changed[i].blob.push('x'),
                        1 => changed[i].mode = "100755".into(),
                        2 => changed[i].path.push('x'),
                        _ => {
                            changed.remove(i);
                        }
                    }
                    let moved = key("test", &[("image", "ubuntu24")], &changed, &spec) != k;
                    let renamed_into_input = what == 2 && spec.is_input(&changed[i].path);
                    if input || renamed_into_input {
                        cx.collect("input changed");
                        prop_assert!(moved, "changing input {:?} ({what}) must move the key", entries[i]);
                    } else {
                        cx.collect("non-input changed");
                        prop_assert!(!moved, "changing non-input {:?} ({what}) must not move the key", entries[i]);
                    }
                },
            )
            .cover("input changed", 30.0)
            .cover("non-input changed", 5.0)
            .check();
        }
    }
}
