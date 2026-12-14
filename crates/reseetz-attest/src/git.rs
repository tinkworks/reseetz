//! The one git query attestations need: a commit's full tree listing.

use std::path::Path;
use std::process::Command;

use crate::{Entry, Error, parse_ls_tree};

/// The entries of `commit`'s tree (`git ls-tree -r -z --full-tree`), run in `repo`.
#[expect(clippy::disallowed_methods, reason = "one git call per run, from a CLI that runs once per push")]
pub fn ls_tree(repo: &Path, commit: &str) -> Result<Vec<Entry>, Error> {
    let args = ["ls-tree", "-r", "-z", "--full-tree", commit];
    let fail = |detail: String| Error::Git { args: args.join(" "), detail };
    if commit.starts_with('-') {
        return Err(fail("not a commit".to_owned()));
    }
    let out = Command::new("git").arg("-C").arg(repo).args(args).output().map_err(|e| fail(e.to_string()))?;
    if !out.status.success() {
        return Err(fail(String::from_utf8_lossy(&out.stderr).trim().to_owned()));
    }
    parse_ls_tree(&String::from_utf8(out.stdout).map_err(|_| fail("a path is not UTF-8".to_owned()))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Rejection, Signers, Statement, hex, public_key, sign, tools_hash, tree_key, verify};

    /// git with no host config, a fixed identity, in `dir`.
    #[expect(clippy::disallowed_methods, reason = "the test builds a real repository")]
    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .output()
            .expect("must succeed");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).expect("must succeed").trim().to_owned()
    }

    fn commit_all(dir: &Path, msg: &str) -> String {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", msg]);
        git(dir, &["rev-parse", "HEAD"])
    }

    /// The whole path on a real repository: sign one commit, verify it there, and reject it on a
    /// commit that changed a file or bumped a tool pin.
    #[test]
    fn a_signature_holds_for_its_commit_only() {
        let dir = reseetz_testkit::Scratch::new("attest-git");
        let d = dir.path();
        git(d, &["init", "-q"]);
        std::fs::create_dir_all(d.join("ci")).expect("must succeed");
        std::fs::write(d.join("ci/tools.txt"), "cargo-deny 0.18.0\n").expect("must succeed");
        std::fs::write(d.join("a b.rs"), "fn main() {}\n").expect("must succeed");
        let signed = commit_all(d, "one");

        let k = crate::generate().expect("must succeed");
        let entries = ls_tree(d, &signed).expect("must succeed");
        let st = Statement { key: tree_key(&entries), checks: vec!["fmt".into(), "test".into()], tools: tools_hash(&entries), pass: true };
        let att = sign(&k, st).expect("must succeed");
        let signers = Signers::parse(&format!("{} ci\n", hex(&public_key(&k).expect("must succeed")))).expect("must succeed");
        let check = |commit: &str| {
            let e = ls_tree(d, commit).expect("must succeed");
            verify(&att, &tree_key(&e), &tools_hash(&e), &signers, &["test".to_owned()])
        };
        assert_eq!(check(&signed).expect("must succeed").signer, "ci");

        std::fs::write(d.join("a b.rs"), "fn main() { panic!() }\n").expect("must succeed");
        let edited = commit_all(d, "two");
        assert!(matches!(check(&edited), Err(Rejection::TreeMismatch { .. })));

        // Same file back, tools bumped: the tree differs, and so do the tools.
        std::fs::write(d.join("a b.rs"), "fn main() {}\n").expect("must succeed");
        std::fs::write(d.join("ci/tools.txt"), "cargo-deny 0.19.0\n").expect("must succeed");
        let bumped = commit_all(d, "three");
        assert!(matches!(check(&bumped), Err(Rejection::TreeMismatch { .. })));

        assert!(ls_tree(d, "--output=x").is_err(), "an option is not a commit");
        assert!(ls_tree(d, "no-such-commit").is_err());
    }
}
