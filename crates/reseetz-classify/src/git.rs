//! The checkout's tracked files and a commit's changed paths, from `git`.

use std::path::Path;

/// `git -c core.quotePath=false <args>` in `root`; its stdout, or what went wrong.
pub fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    #[expect(clippy::disallowed_methods, reason = "git is where the tracked files and the diff come from; one call per run")]
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    String::from_utf8(out.stdout).map_err(|e| format!("git {}: {e}", args.join(" ")))
}

/// Every tracked path, sorted. A source tree with no `.git` (an archive of a commit, which is what mek's
/// machines test) has only the commit's files and cargo's `target` directories: there, every other file.
pub fn tracked(root: &Path) -> Result<Vec<String>, String> {
    let mut paths = Vec::new();
    // A worktree's `.git` is a file.
    if root.join(".git").exists() {
        paths.extend(git(root, &["ls-files"])?.lines().map(str::to_owned));
    } else {
        walk(root, "", &mut paths)?;
    }
    paths.sort();
    Ok(paths)
}

/// Adds every file below `root`/`dir` to `paths`, relative to `root`, except in `target` directories.
fn walk(root: &Path, dir: &str, paths: &mut Vec<String>) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", root.join(dir).display());
    for entry in std::fs::read_dir(root.join(dir)).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        let name = entry.file_name().into_string().map_err(|n| format!("{dir}: {} is not UTF-8", n.display()))?;
        let path = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
        // A link is a file here, as it is to git.
        if !entry.file_type().map_err(fail)?.is_dir() {
            paths.push(path);
        } else if name != "target" {
            walk(root, &path, paths)?;
        }
    }
    Ok(())
}

/// The paths HEAD changed against its first parent. `--no-renames`: a rename is listed at its old
/// path too, so code moved to docs/ doesn't look like a change to docs/ alone.
pub fn changed(root: &Path) -> Result<Vec<String>, String> {
    Ok(git(root, &["diff", "--name-only", "--no-renames", "HEAD^1", "HEAD"])?.lines().map(str::to_owned).collect())
}

/// Whether HEAD has a parent (a new repository's first commit has none).
pub fn has_parent(root: &Path) -> bool {
    git(root, &["rev-parse", "-q", "--verify", "HEAD^1"]).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// mek's machines test an archive of the commit: with no `.git`, the files are what is there.
    #[test]
    fn a_tree_without_git_lists_its_files() {
        let scratch = reseetz_testkit::Scratch::new("classify-tracked");
        let root = scratch.path();
        for path in ["b/c/d.rs", "a.txt", ".github/x.yml", "target/debug/out", "b/target/out"] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("create the directory");
            std::fs::write(file, "").expect("write the file");
        }
        assert_eq!(tracked(root), Ok([".github/x.yml", "a.txt", "b/c/d.rs"].map(str::to_owned).to_vec()));
        assert!(tracked(&root.join("missing")).is_err());

        // With a `.git`, git's answer or its error, never the walk's.
        std::fs::write(root.join(".git"), "gitdir: nowhere").expect("write .git");
        assert!(tracked(root).is_err_and(|e| e.starts_with("git ls-files: ")));
    }
}
