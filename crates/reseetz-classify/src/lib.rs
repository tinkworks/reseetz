//! Maps a change to the CI jobs it needs and lists each job's inputs (#107).
//!
//! - [`rules`]: which jobs a path needs, from `ci/paths.txt` as `scripts/ci/changes.sh` reads it
//!   (which CI still runs as each job's first step; a test keeps the two in step).
//! - [`event`]: what a CI event runs (`EVENT=… changes.sh`).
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
        assert_eq!(ids, ["lint", "cross", "test"], "the pull request jobs whose steps changes.sh can skip");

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
                    // changes.sh names the scripts it classifies; it runs none of them.
                    if script != "scripts/ci/changes.sh" {
                        todo.push(read(script));
                    }
                }
            }
        }
        assert!(used.contains("scripts/ci/target-cap.sh"), "found through recover.sh: {used:?}");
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
            ["Cargo.lock", "crates/reseetz-core/src/quota.rs", "docs/ci.md", "docs/verification/JobLease.cfg"].map(str::to_owned).into();
        let got = inputs(&rules::checkout_rules(), &repo_root(), &tracked);
        let want = [
            ("loom", "Cargo.lock"),
            ("loom", "crates/reseetz-core/src/quota.rs"),
            ("release", "Cargo.lock"),
            ("rust", "Cargo.lock"),
            ("rust", "crates/reseetz-core/src/quota.rs"),
            ("tla", "docs/verification/JobLease.cfg"),
        ]
        .map(|(j, p)| (j.to_owned(), p.to_owned()));
        assert_eq!(got, want);
    }

    /// The Rust port decides every tracked path (and a few that aren't there) as `changes.sh` does:
    /// one bash process runs its `load_rules`, `needs_of`, `kani_crates` and `formal` functions over
    /// the list. The rules are the same file; this checks the two matchers and the rules that read
    /// a file's contents.
    #[cfg(unix)]
    #[test]
    fn rules_agree_with_changes_sh_on_every_tracked_path() {
        let root = repo_root();
        let mut paths = git::tracked(&root).unwrap_or_else(|e| panic!("{e}"));
        paths.extend(
            ["docs/new.md", "NEW.md", ".github/new.md", "LICENSE-X", "crates/x/src/a.rs", ".github/workflows/new.yml", "x/y.md", "a.rs"]
                .map(str::to_owned),
        );
        paths.push("web/new.ts".to_owned()); // strip:web
        paths.push(".bazelnew".to_owned()); // strip:bazel
        let script = repo_root().join("scripts/ci/changes.sh");
        let text = std::fs::read_to_string(&script).expect("read changes.sh");
        let body = |name: &str| {
            let start = text.find(&format!("\n{name}() {{\n")).unwrap_or_else(|| panic!("changes.sh has {name}()"));
            let end = start + text[start..].find("\n}\n").expect("the function ends");
            text[start..end + 3].to_owned()
        };
        let program = format!(
            "{}{}{}{}\nload_rules\nprintf 'kani_crates\\t%s\\n' \"$(kani_crates | paste -sd' ' -)\"\nwhile IFS= read -r p; do\n  needs_of \"$p\"\n  formal \"$p\"\n  printf '%s\\t%s\\t%s\\n' \"$p\" \"$NEEDS\" \"$FORMAL\"\ndone\n",
            body("load_rules"),
            body("needs_of"),
            body("kani_crates"),
            body("formal"),
        );
        let stdin = paths.join("\n") + "\n";
        #[expect(clippy::disallowed_methods, reason = "runs changes.sh itself, once, to compare with the port")]
        let mut child = std::process::Command::new("bash")
            .args(["-c", &program])
            .current_dir(&root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("run bash");
        {
            use std::io::Write as _;
            child.stdin.take().expect("stdin").write_all(stdin.as_bytes()).expect("write paths");
        }
        let out = child.wait_with_output().expect("bash finishes");
        assert!(out.status.success(), "bash failed: {}", String::from_utf8_lossy(&out.stderr));
        let show = |f: Vec<Formal>| {
            f.into_iter()
                .map(|f| match f {
                    Formal::Tla => "tla".to_owned(),
                    Formal::Loom => "loom".to_owned(),
                    Formal::Kani(c) => format!("kani:{c}"),
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut lines = stdout.lines();
        let sh_kani = lines.next().and_then(|l| l.strip_prefix("kani_crates\t")).expect("kani_crates first");
        let rs_kani = show(rules::kani_crates(&root).into_iter().map(Formal::Kani).collect());
        assert_eq!(sh_kani, rs_kani, "kani_crates");
        let rules = rules::checkout_rules();
        let mut diffs = Vec::new();
        let mut count = 0;
        for line in lines {
            count += 1;
            let mut f = line.split('\t');
            let (p, sh_needs, sh_formal) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next().unwrap_or(""));
            // As written in the file: `-` is none.
            let sh_needs = sh_needs.split_whitespace().filter(|w| *w != "-").collect::<Vec<_>>().join(" ");
            let sh_needs = sh_needs.as_str();
            let rs_needs = rules.needs(p).join(" ");
            let rs_formal = show(rules::read_formal(&root, p));
            if (sh_needs, sh_formal) != (rs_needs.as_str(), rs_formal.as_str()) {
                diffs.push(format!("{p}: changes.sh [{sh_needs}] [{sh_formal}], reseetz-classify [{rs_needs}] [{rs_formal}]"));
            }
        }
        assert_eq!(count, paths.len(), "one line per path");
        assert!(diffs.is_empty(), "the rules disagree:\n{}", diffs.join("\n"));
    }
}
