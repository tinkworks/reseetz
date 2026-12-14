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

/// Every tracked path, sorted.
pub fn tracked(root: &Path) -> Result<Vec<String>, String> {
    let mut paths: Vec<String> = git(root, &["ls-files"])?.lines().map(str::to_owned).collect();
    paths.sort();
    Ok(paths)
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
