//! Maps a change to the CI jobs it needs and lists each job's inputs (#107).
//!
//! - [`rules`]: which jobs a path needs, from `ci/paths.txt` (which `scripts/prepush.sh` runs
//!   through this crate's `needs` command).
//! - [`event`]: what a CI event runs (the `event` command).
//! - [`inputs`]: each job's input set: the tracked paths a change to which runs it, the set a result
//!   cache key hashes (#105).
//! - [`reads`]: files code reads from the checkout, and the audit that fails when a change to one
//!   could skip the job that runs its reader.
//! - [`trace`]: the files tests really read, from an strace log of a run, checked against those.

pub mod event;
pub mod git;
pub mod reads;
pub mod rules;
pub mod trace;

use rules::{Formal, Rules};
use std::path::Path;

/// Every `(job, path)`: `path` is an input of `job`. Jobs are `rust`, `tla`, `loom`,
/// `kani:<crate>` and `release` (the e2e release-script tests); a path may be an input of several.
pub fn inputs(rules: &Rules, root: &Path, tracked: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for path in tracked {
        if !rules.not_rust(path) {
            out.push(("rust".to_owned(), path.clone()));
        }
        if rules.release_tests(path) {
            out.push(("release".to_owned(), path.clone()));
        }
        let mut jobs: Vec<Formal> = rules.formal(root, path);
        jobs.sort();
        jobs.dedup();
        for job in jobs {
            let name = match job {
                Formal::Tla => "tla".to_owned(),
                Formal::Loom => "loom".to_owned(),
                Formal::Kani(c) => format!("kani:{c}"),
            };
            out.push((name, path.clone()));
        }
    }
    out.sort();
    out
}

/// Every read in the checkout at `root` (scanned and declared) and the audit's findings. Only
/// sources a change to which runs the Rust jobs are scanned: the audit is about the code those
/// jobs run, and code built elsewhere (a skill's template, say) is not, nor would its change rerun this.
#[expect(clippy::case_sensitive_file_extension_comparisons, reason = "a Rust source is `*.rs`, as cargo names them")]
pub fn audit_checkout(root: &Path) -> Result<(Vec<reads::Read>, Vec<reads::Finding>), String> {
    let rules = Rules::load(root)?;
    let tracked = git::tracked(root)?;
    let mut all = Vec::new();
    for source in tracked.iter().filter(|p| p.ends_with(".rs") && !rules.not_rust(p)) {
        let Ok(bytes) = std::fs::read(root.join(source)) else { continue };
        all.extend(reads::scan(source, reads::crate_of(source, &tracked), &String::from_utf8_lossy(&bytes)));
    }
    let text = std::fs::read_to_string(root.join(reads::DECLARED)).unwrap_or_default();
    all.extend(reads::declared(&text));
    let findings = reads::audit(&rules, &all, &tracked, &reads::accepted(&text));
    Ok((all, findings))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> std::path::PathBuf {
        let dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
        std::path::absolute(Path::new(&dir).join("../..")).expect("an absolute root")
    }

    /// Every file a test in this repository reads from the checkout reruns the Rust jobs when it
    /// changes. A failure names the reader and the path: make the path run the Rust jobs (`rust` in
    /// `ci/paths.txt`), or read something else.
    #[test]
    fn no_read_in_this_repository_can_be_skipped() {
        let (all, findings) = audit_checkout(&repo_root()).unwrap_or_else(|e| panic!("{e}"));
        let has = |path: &str| all.iter().any(|r| r.input == reads::Input::Path(path.to_owned()));
        assert!(has("docs/benchmarks.md") && has("AGENTS.md"), "the scan found e2e's repo_file reads: {all:?}");
        let shown: Vec<String> = findings.iter().map(|f| format!("{}:{} reads {}", f.read.source, f.read.line, f.path)).collect();
        assert!(shown.is_empty(), "a change to these skips the job that runs their reader:\n{}", shown.join("\n"));
    }

    /// The strings of the `reads` list in a manifest's `[package.metadata.one-unit]` table.
    fn one_unit_reads(manifest: &str) -> Vec<String> {
        let Some((_, table)) = manifest.split_once("\n[package.metadata.one-unit]\n") else { return Vec::new() };
        let table = table.split("\n[").next().unwrap_or(table);
        let Some((_, list)) = table.split_once("reads = [") else { return Vec::new() };
        let list = list.split(']').next().unwrap_or(list);
        list.split('"').skip(1).step_by(2).map(str::to_owned).collect()
    }

    /// `one-unit affected`, as AGENTS.md gives it, skips a change under an `--ignore`d path, so a crate
    /// that reads a file there names it in its manifest's `reads`: a change to it then tests the crate.
    #[test]
    fn one_unit_ignores_no_file_a_crate_reads() {
        let root = repo_root();
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        let agents = read("AGENTS.md");
        let command = agents.split('`').find(|c| c.starts_with("one-unit affected ")).expect("AGENTS.md has the command");
        let ignored: Vec<&str> = command.split(" --ignore ").skip(1).map(str::trim).collect();
        assert!(ignored.contains(&"docs"), "the command's ignores: {ignored:?}");
        let under = |path: &str, dir: &str| path == dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'));

        let tracked = git::tracked(&root).unwrap_or_else(|e| panic!("{e}"));
        let (all, _) = audit_checkout(&root).unwrap_or_else(|e| panic!("{e}"));
        let mut checked = 0;
        let mut missing = std::collections::BTreeSet::new();
        // The declared reads name no crate; each one's comment says who reads it.
        for r in all.iter().filter(|r| r.source != reads::DECLARED) {
            let krate = reads::crate_of(&r.source, &tracked);
            for path in reads::covered(&r.input, &tracked) {
                if !ignored.iter().any(|i| under(&path, i)) {
                    continue;
                }
                checked += 1;
                let named = one_unit_reads(&read(&format!("{krate}/Cargo.toml")));
                if !named.iter().filter_map(|n| reads::join(krate, n)).any(|n| under(&path, &n)) {
                    missing.insert(format!("{krate}/Cargo.toml: {path}, read at {}:{}", r.source, r.line));
                }
            }
        }
        assert!(checked > 0, "the scan found the reads of docs/");
        assert!(missing.is_empty(), "name these in `[package.metadata.one-unit] reads`: {missing:#?}");
    }

    /// Whether `text` names the file `name`, not as part of a longer name. Comment lines don't count.
    fn names(text: &str, name: &str) -> bool {
        let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        text.lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .any(|line| line.match_indices(name).any(|(i, _)| !line[..i].ends_with(word) && !line[i + name.len()..].starts_with(word)))
    }

    /// Every script that `lint`, `cross` or `test` runs on a pull request, itself or through another
    /// script, reruns them when it changes. A failure names a script to give `rust` in
    /// `ci/paths.txt`.
    #[test]
    fn rust_jobs_scripts_are_rust() {
        const WORKFLOW: &str = ".github/workflows/ci.yml";
        const TOOLCHAIN: &str = ".github/actions/toolchain/action.yml";
        let root = repo_root();
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        let workflow = read(WORKFLOW);
        let (_, jobs) = workflow.split_once("\njobs:\n").expect("ci.yml has jobs");
        // One text per job: a job's id is the only key indented by exactly two spaces.
        let mut texts: Vec<(String, String)> = Vec::new();
        for line in jobs.lines() {
            let id = line.strip_prefix("  ").and_then(|l| l.strip_suffix(':')).filter(|l| !l.starts_with([' ', '#']));
            if let Some(id) = id {
                texts.push((id.to_owned(), String::new()));
            } else if let Some((_, text)) = texts.last_mut() {
                text.push_str(line);
                text.push('\n');
            }
        }
        texts.retain(|(_, t)| {
            t.contains("steps.changes.outputs.rust == 'true'") && !t.contains("    if: github.event_name != 'pull_request' && ")
        });
        let ids: Vec<&str> = texts.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["lint", "cross", "test"], "the pull request jobs whose steps the classifier can skip");

        let scripts: Vec<String> = git::tracked(&root)
            .unwrap_or_else(|e| panic!("{e}"))
            .into_iter()
            .filter(|p| (p.starts_with("scripts/") || p.starts_with("ci/")) && !p.contains(".test."))
            .collect();
        let mut todo: Vec<String> = texts.into_iter().map(|(_, text)| text).collect();
        todo.push(read(TOOLCHAIN));
        let mut used = std::collections::BTreeSet::new();
        while let Some(text) = todo.pop() {
            for script in &scripts {
                let name = script.rsplit('/').next().unwrap_or(script);
                if !used.contains(script) && names(&text, name) {
                    used.insert(script.clone());
                    todo.push(read(script));
                }
            }
        }
        assert!(used.contains("scripts/ci/ci-setup.sh"), "found in ci.yml: {used:?}");
        let rules = rules::checkout_rules();
        let skipped: Vec<&String> = used.iter().filter(|p| rules.not_rust(p)).collect();
        assert!(skipped.is_empty(), "lint, cross or test runs these, and a change to them skips those jobs: {skipped:?}");

        // This test reads them, which the `Reads` workflow would report on main.
        used.extend([WORKFLOW, TOOLCHAIN].map(str::to_owned));
        let (known, _) = audit_checkout(&root).unwrap_or_else(|e| panic!("{e}"));
        let missing: Vec<&String> = used.iter().filter(|p| !known.iter().any(|r| r.input == reads::Input::Path((*p).clone()))).collect();
        assert!(missing.is_empty(), "declare these in {}: {missing:?}", reads::DECLARED);
    }

    #[test]
    fn inputs_follow_the_rules() {
        let tracked: Vec<String> =
            ["Cargo.lock", "crates/reseetz-core/src/wait.rs", "docs/ci.md", "docs/verification/JobLease.cfg"].map(str::to_owned).into();
        let got = inputs(&rules::checkout_rules(), &repo_root(), &tracked);
        let want = [
            ("loom", "Cargo.lock"),
            ("release", "Cargo.lock"),
            ("rust", "Cargo.lock"),
            ("rust", "crates/reseetz-core/src/wait.rs"),
            ("tla", "docs/verification/JobLease.cfg"),
        ]
        .map(|(j, p)| (j.to_owned(), p.to_owned()));
        assert_eq!(got, want);
    }
}
