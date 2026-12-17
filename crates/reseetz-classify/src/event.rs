//! What a CI event runs (the `event` command): a pull request, a push, the merge queue or a dispatch.
//!
//! A pull request (and only a pull request) runs what its changes need, and never Kani: installing
//! it takes over a minute. Anything else runs everything. A push to main runs Kani for the crates
//! its last commit changed; a dispatch runs every harness, so a red one can be bisected.

use crate::git;
use crate::rules::{Outcome, Rules, kani_crates};
use std::path::Path;

/// The outcome for `event` (`GITHUB_EVENT_NAME`; empty when unset) on the checkout at `root`.
pub fn decide(root: &Path, event: &str) -> Result<Outcome, String> {
    if event == "pull_request" {
        // A PR checkout is the merge commit; its first parent is the base branch tip.
        let paths = git::changed(root)?;
        return Ok(Outcome { kani: Vec::new(), ..Rules::load(root)?.classify(root, paths.iter().map(String::as_str)) });
    }
    let kani = match event {
        "push" => {
            let paths = if git::has_parent(root) { git::changed(root)? } else { git::tracked(root)? };
            Rules::load(root)?.classify(root, paths.iter().map(String::as_str)).kani
        }
        e if e.ends_with("_dispatch") => kani_crates(root),
        _ => Vec::new(),
    };
    Ok(Outcome::everything(kani))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reseetz_testkit::Scratch;

    // Split, so this file isn't itself a Kani source to the rules it tests.
    const HARNESS: &str = concat!("#[cf", "g(kani)] mod proofs {}\n");

    fn run(root: &Path, args: &[&str]) {
        git::git(root, args).unwrap_or_else(|e| panic!("{e}"));
    }

    fn commit(root: &Path, msg: &str) {
        run(root, &["add", "-A"]);
        run(root, &["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-qm", msg]);
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    fn append(path: &Path, text: &str) {
        let old = std::fs::read_to_string(path).expect("read");
        std::fs::write(path, old + text).expect("write");
    }

    fn check(root: &Path, event: &str, want: &str, why: &str) {
        let o = decide(root, event).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(format!("rust={} kani={}", o.rust, o.kani.join(" ")), want, "{event}: {why}");
    }

    /// The event table of changes.test.sh, in a throwaway repository whose only Kani crate is
    /// `proved`.
    #[test]
    fn what_each_event_runs() {
        let dir = Scratch::new("classify-events");
        let root: &Path = &dir;
        run(root, &["init", "-q"]);
        let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
        let rules = std::fs::read_to_string(Path::new(&manifest_dir).join("../../ci/paths.txt")).expect("read the path rules");
        write(&root.join(crate::rules::PATHS_TXT), &rules);
        write(&root.join("crates/proved/src/lib.rs"), HARNESS);
        write(&root.join("apps/none/src/main.rs"), "fn main() {}\n");
        commit(root, "first");
        check(root, "push", "rust=true kani=proved", "a repository's first commit");
        append(&root.join("crates/proved/src/lib.rs"), "// edit\n");
        commit(root, "proved");
        check(root, "push", "rust=true kani=proved", "the last commit touched a Kani crate");
        check(root, "pull_request", "rust=true kani=", "a PR never runs Kani");
        check(root, "merge_group", "rust=true kani=", "nor does the merge queue");
        append(&root.join("apps/none/src/main.rs"), "// edit\n");
        commit(root, "other");
        check(root, "push", "rust=true kani=", "the last commit touched no Kani crate");
        check(root, "repository_dispatch", "rust=true kani=proved", "a dispatch runs every harness");
        check(root, "workflow_dispatch", "rust=true kani=proved", "a dispatch runs every harness");
        // A rename counts at its old path too: git would otherwise report only where the file went.
        write(&root.join("crates/proved/src/more.rs"), HARNESS);
        commit(root, "a second file with harnesses");
        std::fs::create_dir_all(root.join("docs")).expect("mkdir");
        run(root, &["mv", "crates/proved/src/lib.rs", "docs/moved.md"]);
        commit(root, "code moved to docs");
        check(root, "pull_request", "rust=true kani=", "code moved to docs/");
        check(root, "push", "rust=true kani=proved", "code moved out of a Kani crate");
        run(root, &["mv", "docs/moved.md", "docs/again.md"]);
        commit(root, "docs moved");
        check(root, "pull_request", "rust=false kani=", "a document moved within docs/");
    }
}
