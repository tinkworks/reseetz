//! Which CI jobs a change to a path needs: the classifier of `ci/paths.txt`, whose header says how
//! to read it.
//!
//! The path rules are data, `ci/paths.txt` ([`Rules`]), read here and by no other shell script:
//! `scripts/prepush.sh` runs this crate's `needs` command, and CI's per-job plan comes from
//! `ci-verdict.toml`. The rules that read a file's contents ([`read_formal`]) are here too.

use std::path::Path;

/// The path rules, from the repository root. Read at run time: a crate embeds only its own files.
pub const PATHS_TXT: &str = "ci/paths.txt";

/// Every check a rule may name (the header of `ci/paths.txt` says what each runs).
pub const CHECKS: &[&str] = &["cargo", "deny", "kani", "loom", "prepush", "release", "rust", "tla", "unsafe"];

/// One line of `ci/paths.txt`: a pattern and the checks a path it matches needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub pattern: String,
    pub needs: Vec<String>,
}

/// The rules of `ci/paths.txt`, in order: the first that matches a path decides its checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rules {
    pub rules: Vec<Rule>,
    /// `rust` alone: what a path no rule matches needs.
    default: Vec<String>,
}

impl Rules {
    /// The rules of `text`: `#` starts a comment, a line's first word is its pattern and the rest
    /// its checks, `-` meaning none.
    pub fn parse(text: &str) -> Rules {
        let rules = text
            .lines()
            .filter_map(|line| {
                let mut words = line.split('#').next().unwrap_or("").split_whitespace();
                let pattern = words.next()?.to_owned();
                Some(Rule { pattern, needs: words.filter(|w| *w != "-").map(str::to_owned).collect() })
            })
            .collect();
        Rules { rules, default: vec!["rust".to_owned()] }
    }

    /// The rules of the checkout at `root`.
    pub fn load(root: &Path) -> Result<Rules, String> {
        let path = root.join(PATHS_TXT);
        std::fs::read_to_string(&path).map(|t| Rules::parse(&t)).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The checks a change to `path` needs: those of the first rule that matches it, or `rust`.
    pub fn needs(&self, path: &str) -> &[String] {
        self.rules.iter().find(|r| glob(&r.pattern, path)).map_or(self.default.as_slice(), |r| r.needs.as_slice())
    }

    fn has(&self, path: &str, check: &str) -> bool {
        self.needs(path).iter().any(|c| c == check)
    }

    /// Whether a change to `path` can skip the Rust jobs a PR runs (lint, cross, test).
    pub fn not_rust(&self, path: &str) -> bool {
        !self.has(path, "rust")
    }

    /// Whether a change to `path` reruns the e2e release-script tests on a pull request.
    pub fn release_tests(&self, path: &str) -> bool {
        self.has(path, "release")
    }

    /// The formal checks a change to `path` reruns: those its rule names, then those its contents
    /// call for ([`read_formal`]).
    pub fn formal(&self, root: &Path, path: &str) -> Vec<Formal> {
        let mut out = Vec::new();
        if self.has(path, "tla") {
            out.push(Formal::Tla);
        }
        if self.has(path, "loom") {
            out.push(Formal::Loom);
        }
        if self.has(path, "kani") {
            out.extend(kani_crates(root).into_iter().map(Formal::Kani));
        }
        out.extend(read_formal(root, path));
        out
    }

    /// Classifies changed `paths` against the checkout at `root`. Empty paths are ignored.
    pub fn classify<'a>(&self, root: &Path, paths: impl IntoIterator<Item = &'a str>) -> Outcome {
        let mut out = Outcome::default();
        for path in paths.into_iter().filter(|p| !p.is_empty()) {
            out.rust |= !self.not_rust(path);
            out.release |= self.release_tests(path);
            for f in self.formal(root, path) {
                match f {
                    Formal::Tla => out.tla = true,
                    Formal::Loom => out.loom = true,
                    Formal::Kani(name) => {
                        if !out.kani.contains(&name) {
                            out.kani.push(name);
                        }
                    }
                }
            }
        }
        out
    }
}

/// Classifies changed `paths` with the rules of the checkout at `root`.
pub fn classify<'a>(root: &Path, paths: impl IntoIterator<Item = &'a str>) -> Result<Outcome, String> {
    Ok(Rules::load(root)?.classify(root, paths))
}

/// The rules of this checkout, for tests.
#[cfg(test)]
pub(crate) fn checkout_rules() -> Rules {
    // Run time, not `env!`: see docs/development.md, "Baked paths".
    let dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    Rules::load(&Path::new(&dir).join("../..")).unwrap_or_else(|e| panic!("{e}"))
}

/// Whether `pattern` matches all of `path`: `*` matches any run of characters, `/` included (a
/// shell `case` pattern with no other wildcard).
pub fn glob(pattern: &str, path: &str) -> bool {
    let (p, s) = (pattern.as_bytes(), path.as_bytes());
    let (mut pi, mut si) = (0, 0);
    // The last `*` seen and the path index it was tried at, to backtrack to.
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if p.get(pi) == Some(&b'*') {
            star = Some((pi, si));
            pi += 1;
        } else if p.get(pi) == Some(&s[si]) {
            pi += 1;
            si += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

/// A formal check a path change reruns (docs/verification.md).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Formal {
    Tla,
    Loom,
    /// The Kani harnesses of this crate.
    Kani(String),
}

/// Whether `line` holds a `cfg(` whose rest names `word` as a whole word (grep `cfg\(.*\bword\b`).
fn cfg_names(line: &str, word: &str) -> bool {
    let Some(at) = line.find("cfg(") else { return false };
    let rest = &line[at + "cfg(".len()..];
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    rest.match_indices(word).any(|(i, _)| {
        let before = rest[..i].chars().next_back().is_none_or(|c| !is_word(c));
        let after = rest[i + word.len()..].chars().next().is_none_or(|c| !is_word(c));
        before && after
    })
}

fn file_has(path: &Path, word: &str) -> bool {
    std::fs::read(path).is_ok_and(|b| String::from_utf8_lossy(&b).lines().any(|l| cfg_names(l, word)))
}

/// Whether any file under `dir` (recursively) has a Kani `cfg`.
fn dir_has_kani(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    entries.flatten().any(|e| {
        let path = e.path();
        if path.is_dir() { dir_has_kani(&path) } else { file_has(&path, "kani") }
    })
}

/// Every crate with Kani harnesses (`crates/*` then `apps/*`, sorted): what a change to the tool
/// or its runner must re-check.
pub fn kani_crates(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for parent in ["crates", "apps"] {
        let Ok(entries) = std::fs::read_dir(root.join(parent)) else { continue };
        let mut names: Vec<String> = entries.flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
        names.sort();
        for name in names {
            if dir_has_kani(&root.join(parent).join(&name).join("src")) {
                out.push(name);
            }
        }
    }
    out
}

/// The formal checks the checkout at `root` calls for when `path` changes (`formal`):
/// a file with loom tests reruns loom, any source of a crate with Kani harnesses its Kani.
#[expect(clippy::case_sensitive_file_extension_comparisons, reason = "a Rust source is `*.rs`, as cargo names them")]
pub fn read_formal(root: &Path, path: &str) -> Vec<Formal> {
    let mut out = Vec::new();
    if path.ends_with(".rs") && file_has(&root.join(path), "loom") {
        out.push(Formal::Loom);
    }
    // The loom dev-dependency, not the workspace-wide `check-cfg` line a crate may repeat.
    if path.ends_with("/Cargo.toml")
        && std::fs::read(root.join(path)).is_ok_and(|b| String::from_utf8_lossy(&b).lines().any(|l| l.starts_with(LOOM_DEV_DEPENDENCIES)))
    {
        out.push(Formal::Loom);
    }
    if let Some(name) = source_crate(path)
        && let Some((dir, _)) = path.split_once("/src/")
        && dir_has_kani(&root.join(dir).join("src"))
    {
        out.push(Formal::Kani(name.to_owned()));
    }
    out
}

/// Split, here and in the tests: a line with the whole `cfg` and `loom` or `kani` would make this
/// file a loom test or a Kani source to the rules it holds.
const LOOM_DEV_DEPENDENCIES: &str = concat!("[target.'cf", "g(loom)'.dev-dependencies]");

/// The crate name of a path under `crates/<name>/src/` or `apps/<name>/src/`.
fn source_crate(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("crates/").or_else(|| path.strip_prefix("apps/"))?;
    let (name, after) = rest.split_once('/')?;
    (!name.is_empty() && after.starts_with("src/")).then_some(name)
}

/// What a set of changed paths needs, as `classify` prints it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub rust: bool,
    pub tla: bool,
    pub loom: bool,
    /// Crates whose Kani harnesses to run, in first-seen order.
    pub kani: Vec<String>,
    /// The e2e release-script tests.
    pub release: bool,
}

impl Outcome {
    /// Everything but Kani, which `kani` names.
    pub fn everything(kani: Vec<String>) -> Outcome {
        Outcome { rust: true, tla: true, loom: true, kani, release: true }
    }

    /// `rust=…`, `tla=…`, `loom=…`, `kani=…`, `release=…` lines.
    pub fn render(&self) -> String {
        format!("rust={}\ntla={}\nloom={}\nkani={}\nrelease={}\n", self.rust, self.tla, self.loom, self.kani.join(" "), self.release)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> std::path::PathBuf {
        // Run time, not `env!`: see docs/development.md, "Baked paths".
        let dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
        Path::new(&dir).join("../..")
    }

    /// The rules of this checkout.
    fn rules() -> Vec<Rule> {
        Rules::load(&root()).unwrap_or_else(|e| panic!("{e}")).rules
    }

    /// One row of the path-rule table: the expected `key=value` line, then the changed paths. The formal
    /// rows read the checkout, where no file has loom tests or Kani harnesses today.
    fn check(want: &str, paths: &[&str]) {
        let got = classify(&root(), paths.iter().copied()).unwrap_or_else(|e| panic!("{e}")).render();
        let key = want.split_once('=').expect("key=value").0;
        let line = got.lines().find(|l| l.starts_with(&format!("{key}="))).expect("a line per key");
        assert_eq!(line, want, "{paths:?}");
    }

    #[test]
    fn the_rows_of_changes_test_sh() {
        check("rust=false", &["docs/ci.md"]);
        check("rust=false", &["CHANGELOG.md", "LICENSE-MIT"]);
        check("rust=true", &["CONTRIBUTING.md"]);
        check("rust=false", &[".github/workflows/audit.yml", ".github/workflows/new.yml"]);
        check("rust=true", &[".github/workflows/release.yml"]);
        check("rust=false", &["scripts/ci/vm.py", "scripts/ci/vm.test.sh", "ci/vm/provision.sh"]);
        check("rust=false", &["scripts/prepush.sh", ".githooks/pre-push", "Makefile", "repo-rules.toml"]);
        check("rust=true", &["scripts/ci/ci-setup.sh"]);
        check("rust=true", &["scripts/release/version.sh"]);
        check("rust=true", &["scripts/ci/vm.py", "crates/reseetz-core/src/lib.rs"]);
        check("rust=false", &[".github/ISSUE_TEMPLATE/bug.yml", ".github/pull_request_template.md"]);
        check("rust=false", &["fuzz/fuzz_targets/receipt_parse.rs", ".github/workflows/fuzz.yml"]); // strip:fuzz
        check("rust=true", &["fuzz/Cargo.toml"]); // strip:fuzz
        check("rust=false", &[".github/workflows/hosts.yml", "changelog.d/x.fixed.md"]);
        check("rust=false", &["_typos.toml", ".shellcheckrc"]);
        check("rust=false", &[".bazelrc", "bazel/crate.bzl", ".github/workflows/bazel.yml", "docs/bazel.md"]); // strip:bazel
        check("rust=false", &["scripts/template/init.py", "scripts/template/update.sh"]);
        check("rust=false", &["scripts/repo/labels.sh", ".github/labels.tsv", ".github/home-repository"]);
        check("rust=true", &["ci/tools.txt"]);
        check("rust=true", &["docs/benchmarks.md"]);
        check("rust=true", &["README.md"]);
        check("rust=true", &["AGENTS.md"]);
        check("rust=true", &["crates/reseetz-core/README.md"]);
        check("rust=true", &["Cargo.lock"]);
        check("rust=true", &["rust-toolchain.toml"]);
        check("rust=true", &[".cargo/config.toml"]);
        check("rust=true", &[".github/workflows/ci.yml"]);
        check("rust=true", &["scripts/ci/verdict.sh"]);
        check("rust=true", &["docs/ci.md", "crates/reseetz-core/src/lib.rs"]);
        check("rust=false", &[]);
        check("tla=true", &["docs/verification/JobLease.cfg"]);
        check("tla=true", &["scripts/verify.sh"]);
        check("tla=true", &["scripts/ci/pinned-binary.sh"]);
        check("tla=true", &["scripts/ci/tools.sh"]);
        check("tla=false", &["docs/ci.md", "crates/reseetz-jobs/src/mem.rs"]);
        check("loom=true", &["Cargo.lock"]);
        check("loom=false", &["crates/reseetz-core/src/wait.rs", "docs/verification/JobLease.tla"]);
        check("loom=false", &["crates/reseetz-core/Cargo.toml"]);
        check("kani=", &[]);
        check("release=false", &["apps/reseetz/src/main.rs", "crates/reseetz-core/src/lib.rs"]);
        check("release=false", &["docs/ci.md", "README.md"]);
        check("release=true", &["scripts/release/publish.sh"]);
        check("release=true", &["apps/reseetz/src/main.rs", "scripts/release/set-version.sh"]);
        check("release=true", &[".github/workflows/release.yml"]);
        check("release=false", &["changelog.d/x.fixed.md"]);
        check("release=false", &["CHANGELOG.md"]);
        check("release=true", &["Cargo.toml"]);
        check("release=true", &["crates/reseetz-core/Cargo.toml"]);
        check("release=true", &["Cargo.lock"]);
        check("release=true", &["apps/reseetz/tests/e2e.rs"]);
        check("release=true", &["crates/reseetz-testkit/src/lib.rs"]);
        check("release=true", &[".github/workflows/ci.yml"]);
        check("release=true", &["scripts/leak-check.sh"]);
        check("release=true", &["scripts/release/release.sh"]);
        check("release=true", &["ci/tools.txt"]);
        check("release=false", &[]);
    }

    /// A file with loom tests and the manifest with the loom dev-dependency rerun loom; the files beside them don't.
    #[test]
    fn loom_tests_and_their_manifest_rerun_loom() {
        let root = reseetz_testkit::Scratch::new("classify-loom");
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            std::fs::write(path, text).expect("write");
        };
        write("crates/a/src/lib.rs", "pub mod steps;\n");
        write("crates/a/src/steps.rs", concat!("#[cf", "g(all(test, loom))]\nmod loom_tests {}\n"));
        write("crates/a/Cargo.toml", &format!("{LOOM_DEV_DEPENDENCIES}\nloom.workspace = true\n"));
        write("crates/b/Cargo.toml", concat!("unexpected_cfgs = { check-cfg = [\"cf", "g(loom)\"] }\n"));
        for (path, want) in [
            ("crates/a/src/steps.rs", vec![Formal::Loom]),
            ("crates/a/Cargo.toml", vec![Formal::Loom]),
            ("crates/a/src/lib.rs", vec![]),
            ("crates/b/Cargo.toml", vec![]),
        ] {
            assert_eq!(read_formal(&root, path), want, "{path}");
        }
    }

    #[test]
    fn cfg_names_matches_whole_words_after_cfg() {
        const CFG: &str = concat!("cf", "g(");
        assert!(cfg_names(&format!("#[{CFG}kani)]"), "kani"));
        assert!(cfg_names(&format!("#[{CFG}all(test, not(loom)))]"), "loom"));
        assert!(!cfg_names(&format!("#[{CFG}kanine)]"), "kani"));
        assert!(!cfg_names("kani::any(); // no cfg", "kani"));
        assert!(!cfg_names("loom cfg(test)", "loom"));
    }

    #[test]
    fn source_crate_is_the_crate_of_a_source_file() {
        assert_eq!(source_crate("crates/reseetz-core/src/lib.rs"), Some("reseetz-core"));
        assert_eq!(source_crate("apps/reseetz/src/cmd/x.rs"), Some("reseetz"));
        assert_eq!(source_crate("crates/reseetz-core/tests/x.rs"), None);
        assert_eq!(source_crate("tools/x/src/main.rs"), None);
    }

    #[test]
    fn glob_star_matches_any_run_slashes_too() {
        assert!(glob("docs/*", "docs/a/b.md"));
        assert!(glob("*/Cargo.toml", "a/b/Cargo.toml"));
        assert!(glob("crates/*/Cargo.toml", "crates/x/Cargo.toml"));
        assert!(glob("*.md", "a/b.md"));
        assert!(glob("LICENSE*", "LICENSE"));
        assert!(glob("a**b", "ab"));
        assert!(glob("Makefile", "Makefile"));
        assert!(!glob("Makefile", "Makefile.in"));
        assert!(!glob("*/Cargo.toml", "Cargo.toml"));
        assert!(!glob("docs/*", "docs"));
        assert!(!glob("*.rs", "a.rs.bak"));
        assert!(!glob("", "a"));
    }

    #[test]
    fn parse_reads_patterns_checks_and_comments() {
        let rules = Rules::parse("# header\n\na/*   rust  cargo # a note\nb -  # none\n  c\tdeny\n");
        let want = [("a/*", vec!["rust", "cargo"]), ("b", vec![]), ("c", vec!["deny"])]
            .map(|(pattern, needs)| Rule { pattern: pattern.to_owned(), needs: needs.into_iter().map(str::to_owned).collect() });
        assert_eq!(rules.rules, want);
        assert_eq!(rules.needs("a/b"), ["rust", "cargo"]);
        assert_eq!(rules.needs("b"), [] as [String; 0]);
        assert_eq!(rules.needs("d"), ["rust"], "no rule: rust");
    }

    /// A misspelled check would make a path need nothing; a `?` or `[` would mean one thing to bash
    /// and another here.
    #[test]
    fn every_rule_names_known_checks_and_only_star_wildcards() {
        let rules = rules();
        assert_ne!(rules, []);
        for rule in &rules {
            for check in &rule.needs {
                assert!(CHECKS.contains(&check.as_str()), "{}: unknown check {check:?} (known: {CHECKS:?})", rule.pattern);
            }
            assert!(!rule.pattern.contains(['?', '[', ']', '\\', '{', '#']), "{}: only `*` is a wildcard", rule.pattern);
        }
    }

    /// A rule an earlier one already decides is dead: put the narrower pattern above the wider one.
    #[test]
    fn no_rule_is_shadowed_by_an_earlier_one() {
        let rules = rules();
        for (i, rule) in rules.iter().enumerate() {
            let example = rule.pattern.replace('*', "x");
            let first = rules.iter().position(|r| glob(&r.pattern, &example));
            assert_eq!(first, Some(i), "{} is decided by an earlier rule ({example})", rule.pattern);
        }
    }

    mod props {
        use super::super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        /// A set of changes needs the Rust jobs exactly when one of its paths does, in any order:
        /// the per-job input sets (`inputs`) rely on it.
        #[test]
        fn rust_of_a_set_is_any_of_its_paths() {
            let part = gens::constant_from(vec![
                "docs/",
                ".github/",
                "crates/x/",
                "",
                "README",
                ".md",
                "LICENSE",
                "a/",
                "changelog.d/",
                "scripts/template/",
            ]);
            let path = gens::vec(part, 0..=4).map(|parts: Vec<&str>| parts.concat());
            let rules = Rules::load(&super::root()).unwrap_or_else(|e| panic!("{e}"));
            property(gens::vec(path, 0..=5), |_cx, paths: Vec<String>| {
                let root = Path::new("/nonexistent");
                let all = rules.classify(root, paths.iter().map(String::as_str));
                let any = paths.iter().any(|p| !p.is_empty() && !rules.not_rust(p));
                prop_assert_eq!(all.rust, any);
                let reversed = rules.classify(root, paths.iter().rev().map(String::as_str));
                prop_assert_eq!(reversed.rust, all.rust);
            })
            .check();
        }
    }
}
