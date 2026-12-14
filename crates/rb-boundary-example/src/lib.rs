//! Example unsafe boundary crate.
//!
//! The workspace forbids `unsafe_code`. When unsafe is unavoidable (FFI, mmap, signal masks,
//! zero-copy buffers), it lives in a thin boundary crate like this one, listed in repo-rules.toml, whose
//! lints (see Cargo.toml) require a `// SAFETY:` comment on every unsafe block and one unsafe
//! operation per block. Only the module that holds `#![expect(unsafe_code, reason = "...")]` may use unsafe; the
//! rest of the crate, and its callers, stay safe. Its tests run under Miri in CI
//! (`.github/workflows/miri.yml`). See docs/unsafe-boundaries.md.

mod ring;

pub use ring::ByteRing;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    /// Lint keys in `[<prefix>.rust]` and `[<prefix>.clippy]` of a Cargo.toml (comments skipped).
    fn lint_keys(manifest: &str, prefix: &str) -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        let mut section = None;
        for line in manifest.lines().map(str::trim) {
            if line.starts_with('[') {
                section = [".rust]", ".clippy]"]
                    .into_iter()
                    .find(|tool| line == format!("[{prefix}{tool}"))
                    .map(|tool| tool.trim_end_matches(']').trim_start_matches('.'));
                continue;
            }
            if line.starts_with('#') {
                continue;
            }
            if let (Some(tool), Some((key, _))) = (section, line.split_once('=')) {
                keys.insert(format!("{tool}::{}", key.trim()));
            }
        }
        keys
    }

    fn read(path: &str) -> String {
        // Run time, not `env!`: a reused worktree's fresh binary would point at the old checkout.
        let dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
        let path = std::path::Path::new(&dir).join(path);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    }

    /// A boundary crate can't inherit the workspace lints, so it repeats them: adding a lint to
    /// the workspace without adding it here fails this test.
    #[test]
    #[cfg_attr(miri, ignore = "reads files; Miri isolates the file system")]
    fn repeats_every_workspace_lint() {
        let workspace = lint_keys(&read("../../Cargo.toml"), "workspace.lints");
        let own = lint_keys(&read("Cargo.toml"), "lints");
        assert!(workspace.contains("rust::unsafe_code"), "parsed {workspace:?}");
        let missing: Vec<_> = workspace.difference(&own).collect();
        assert!(missing.is_empty(), "add these workspace lints to Cargo.toml: {missing:?}");
        for required in ["rust::unsafe_op_in_unsafe_fn", "clippy::undocumented_unsafe_blocks", "clippy::multiple_unsafe_ops_per_block"] {
            assert!(own.contains(required), "boundary lint {required} missing");
        }
    }

    #[test]
    fn lint_keys_reads_only_the_named_sections() {
        let manifest =
            "[lints.rust]\na = \"deny\"\n[lints.clippy]\nb = \"warn\"\n[workspace.lints.rust]\nc = \"deny\"\n[features]\nd = []\n";
        let keys: Vec<_> = lint_keys(manifest, "lints").into_iter().collect();
        assert_eq!(keys, ["clippy::b", "rust::a"]);
    }
}
