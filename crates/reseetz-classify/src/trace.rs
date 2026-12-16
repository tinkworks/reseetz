//! The repository paths tests really read, from an `strace -f -y` log of a test run, checked
//! against the reads [`crate::reads`] finds in the source and `ci/runtime-reads.txt` declares.
//!
//! The source scan sees only the forms it knows; a read through a variable or a helper it doesn't
//! know is invisible to it, and a pull request that changes only that path could skip its reader.
//! A trace sees every `open`, `stat`, `access`, `readlink` and `execve` a test makes, so on main
//! it finds what the scan missed (`.github/workflows/reads.yml`):
//!
//! - **skippable**: a change to the path would skip the Rust jobs, so it skips the reader. The
//!   bug the audit exists for.
//! - **undeclared**: no scanned or declared read covers the path. A change to it reruns the tests
//!   today (it is Rust under the rules), but a result cache key (#105) built from the declared
//!   inputs would miss it.
//!
//! A read belongs to the test process (`<binary> --exact <name>`, as nextest runs each test) that
//! is its process's nearest ancestor; reads by cargo, nextest and the build are nobody's. Paths
//! under a `target` or `.git` directory are build output and git's own, not inputs.

use crate::reads::{Input, Read, covered, is_accepted, join, literal};
use crate::rules::Rules;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The syscalls to trace, for `strace -e trace=…` (the ones [`Trace::record`] reads paths from,
/// and the ones that make processes).
pub const SYSCALLS: &str =
    "open,openat,openat2,creat,stat,lstat,statx,newfstatat,access,faccessat,faccessat2,readlink,readlinkat,execve,clone,clone3,fork,vfork";

/// How a test touched a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    /// Asked whether it exists, or what it is (`stat`, `access`, `readlink`).
    Probe,
    /// Opened or ran it: its contents (a directory's: its entries) are an input.
    Open,
}

/// One path read in the run, from the root, and the tests that read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Traced {
    pub path: String,
    pub access: Access,
    pub tests: BTreeSet<String>,
}

/// What an strace log says: which process runs which test, and what each test read. Feed every
/// line to [`Trace::learn`], then every line again to [`Trace::record`]: a child's first lines can
/// come before the line that names its parent.
#[derive(Debug, Default)]
pub struct Trace {
    parent: HashMap<u32, u32>,
    test_of: HashMap<u32, String>,
    reads: BTreeMap<String, (Access, BTreeSet<String>)>,
}

/// The pid that starts a line of `strace -f -o`, and the rest.
fn pid(line: &str) -> Option<(u32, &str)> {
    let end = line.find(|c: char| !c.is_ascii_digit())?;
    Some((line[..end].parse().ok()?, line[end..].trim_start()))
}

/// The syscall a line is about, and whether the line resumes an unfinished call.
fn syscall(rest: &str) -> (&str, bool) {
    match rest.strip_prefix("<... ") {
        Some(r) => (r.split(' ').next().unwrap_or(""), true),
        None => (rest.split('(').next().unwrap_or(""), false),
    }
}

/// The value after the line's last ` = `, as text.
fn returned(rest: &str) -> Option<&str> {
    Some(rest.rsplit_once(" = ")?.1.trim_end())
}

/// A path with `.` and `..` resolved (it is absolute; `..` at `/` stays at `/`).
fn normal(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

impl Trace {
    /// Pass one: process ancestry, and which processes are tests.
    pub fn learn(&mut self, line: &str) {
        let Some((pid, rest)) = pid(line) else { return };
        let (name, resumed) = syscall(rest);
        match name {
            "clone" | "clone3" | "fork" | "vfork" => {
                if let Some(child) = returned(rest).and_then(|r| r.parse::<u32>().ok()) {
                    self.parent.insert(child, pid);
                }
            }
            "execve" if !resumed => {
                if let Some(test) = test_name(rest) {
                    self.test_of.insert(pid, test);
                }
            }
            _ => {}
        }
    }

    /// The test a process works for: its own, or its nearest ancestor's.
    fn owner(&self, mut pid: u32) -> Option<&String> {
        for _ in 0..256 {
            if let Some(t) = self.test_of.get(&pid) {
                return Some(t);
            }
            pid = *self.parent.get(&pid)?;
        }
        None
    }

    /// Pass two: the repository paths under `root` (absolute, no trailing `/`) a test read.
    pub fn record(&mut self, line: &str, root: &str) {
        let Some((pid, rest)) = pid(line) else { return };
        let Some(test) = self.owner(pid).cloned() else { return };
        let (name, resumed) = syscall(rest);
        let mut found = Vec::new();
        // `= 3</root/docs/x.md>`: the file an fd-returning call opened, resolved by the kernel.
        if let Some(path) = returned(rest)
            .and_then(|r| r.split_once('<'))
            .filter(|(fd, _)| !fd.is_empty() && fd.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|(_, p)| p.strip_suffix('>'))
        {
            found.push((path.to_owned(), Access::Open));
        }
        if !resumed && let Some(access) = access_of(name) {
            let args = rest[name.len()..].trim_start_matches('(');
            if let Some(path) = quoted_path(args) {
                found.push((path, access));
            }
        }
        for (path, access) in found {
            let path = normal(&path);
            let Some(rel) = path.strip_prefix(root).and_then(|r| r.strip_prefix('/')) else { continue };
            if rel.is_empty() || rel.split('/').any(|c| c == "target" || c == ".git") {
                continue;
            }
            let entry = self.reads.entry(rel.to_owned()).or_insert((access, BTreeSet::new()));
            entry.0 = entry.0.max(access);
            entry.1.insert(test.clone());
        }
    }

    /// Every test the run started.
    pub fn tests(&self) -> BTreeSet<&str> {
        self.test_of.values().map(String::as_str).collect()
    }

    /// Every repository path a test read, sorted.
    pub fn reads(&self) -> Vec<Traced> {
        self.reads.iter().map(|(path, (access, tests))| Traced { path: path.clone(), access: *access, tests: tests.clone() }).collect()
    }
}

/// Both passes over a whole log in memory.
pub fn parse(log: &str, root: &str) -> Trace {
    let mut trace = Trace::default();
    log.lines().for_each(|l| trace.learn(l));
    log.lines().for_each(|l| trace.record(l, root));
    trace
}

/// What a syscall whose first string argument is a path does with it.
fn access_of(name: &str) -> Option<Access> {
    match name {
        "open" | "openat" | "openat2" | "creat" | "execve" => Some(Access::Open),
        "stat" | "lstat" | "statx" | "newfstatat" | "access" | "faccessat" | "faccessat2" | "readlink" | "readlinkat" => {
            Some(Access::Probe)
        }
        _ => None,
    }
}

/// The absolute path a syscall's arguments name: the first string, resolved against the directory
/// fd before it when relative (`AT_FDCWD</dir>, "rel"`, as `-y` prints it). `None` for an empty
/// path (`AT_EMPTY_PATH`) or a relative one with no directory shown.
fn quoted_path(args: &str) -> Option<String> {
    let at = args.find('"')?;
    let (lit, _) = literal(&args[at..])?;
    if lit.starts_with('/') {
        return Some(lit);
    }
    if lit.is_empty() {
        return None;
    }
    let before = &args[..at];
    let dir = before.split_once('<')?.1.split_once('>')?.0;
    let joined = join(dir.trim_start_matches('/'), &lit)?;
    Some(format!("/{joined}"))
}

/// `binary::name` when an `execve` line starts a test: a binary run with `--exact <name>`.
/// The binary's hash suffix is dropped (`e2e-1a2b3c` is `e2e`). Cargo puts test binaries under
/// `deps/`, but nextest can relink one into `build/<crate>/<hash>/out/` (it did from Rust
/// 1.100.1 on), so the directory isn't part of the test: `--exact` is.
fn test_name(rest: &str) -> Option<String> {
    let args = rest.strip_prefix("execve(")?;
    let (binary, after) = literal(args)?;
    // A test binary lives under cargo's `deps/`, or nextest's relink directory
    // `build/<crate>/<hash>/out/`. Anything else (cargo itself) is not a test, whatever its argv.
    if !binary.contains("/deps/") && !(binary.contains("/build/") && binary.contains("/out/")) {
        return None;
    }
    let mut list = after.trim_start().strip_prefix(',')?.trim_start().strip_prefix('[')?;
    let mut argv = Vec::new();
    while let Some((arg, next)) = literal(list) {
        argv.push(arg);
        list = next.trim_start().strip_prefix(',').unwrap_or(next);
        if next.trim_start().starts_with(']') {
            break;
        }
    }
    let name = argv.iter().position(|a| a == "--exact").and_then(|i| argv.get(i + 1))?;
    let file = binary.rsplit('/').next().unwrap_or(&binary);
    let stem = file.rsplit_once('-').map_or(file, |(s, _)| s);
    Some(format!("{stem}::{name}"))
}

/// Why a traced read is a finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A change to this path (the read's, or one under it) skips the Rust jobs.
    Skippable(String),
    /// No scanned or declared read covers the path.
    Undeclared,
}

/// A traced read the source scan and the declarations don't account for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub traced: Traced,
    pub problem: Problem,
}

/// Whether a scanned or declared read covers `path`: the same path, one under it (a directory
/// read whole), or one above it (walking down to a declared path, or `stat`ing its parents).
fn declares(input: &Input, path: &str) -> bool {
    let under = |dir: &str| path.starts_with(dir) && path[dir.len()..].starts_with('/');
    let above = |p: &str| p.starts_with(path) && p[path.len()..].starts_with('/');
    match input {
        Input::Path(d) => {
            let d = d.trim_end_matches('/');
            path == d || under(d) || above(d)
        }
        Input::Prefix(p) => path.starts_with(p.as_str()) || above(p),
    }
}

/// The audit: each traced read whose change could skip its reader, or that nothing declares.
/// `reads` are the scan's and the declarations' ([`crate::audit_checkout`]); `accepted` the
/// `!path` lines, which a trace may read freely.
pub fn audit(rules: &Rules, traced: &[Traced], reads: &[Read], tracked: &[String], accepted: &[String]) -> Vec<Finding> {
    let mut out = Vec::new();
    for t in traced {
        if is_accepted(&t.path, accepted) {
            continue;
        }
        let is_dir = tracked.iter().any(|p| p.starts_with(&t.path) && p[t.path.len()..].starts_with('/'));
        // A directory only `stat`ed: whether it exists, not what is in it.
        if is_dir && t.access == Access::Probe {
            continue;
        }
        let skipped = covered(&Input::Path(t.path.clone()), tracked).into_iter().find(|p| rules.not_rust(p) && !is_accepted(p, accepted));
        let problem = match skipped {
            Some(p) => Problem::Skippable(p),
            None if !reads.iter().any(|r| declares(&r.input, &t.path)) => Problem::Undeclared,
            None => continue,
        };
        out.push(Finding { traced: t.clone(), problem });
    }
    out
}

/// One line per finding: what, which path, and who read it (the first reader, and how many more).
pub fn render(f: &Finding) -> String {
    let mut tests = f.traced.tests.iter();
    let first = tests.next().map_or("", String::as_str);
    let more = match tests.len() {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    match &f.problem {
        Problem::Skippable(p) if *p == f.traced.path => format!("skippable {}: read by {first}{more}", f.traced.path),
        Problem::Skippable(p) => format!("skippable {} (a change to {p}): read by {first}{more}", f.traced.path),
        Problem::Undeclared => format!("undeclared {}: read by {first}{more}", f.traced.path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::checkout_rules;

    const ROOT: &str = "/w/repo";

    /// A nextest run, as `strace -f -qq -y -s 400` writes it: nextest (100) forks a test (200)
    /// that spawns a thread (201) and a `git` (300); cargo (50) reads its own files.
    const LOG: &str = r#"50    openat(AT_FDCWD</w/repo>, "Cargo.toml", O_RDONLY|O_CLOEXEC) = 3</w/repo/Cargo.toml>
100   clone3({flags=CLONE_VM|CLONE_VFORK, exit_signal=SIGCHLD, stack=0x7f, stack_size=0x9000}, 88 <unfinished ...>
200   execve("/w/repo/target/ci/deps/e2e-1a2b3c4d", ["/w/repo/target/ci/deps/e2e-1a2b3c4d", "--exact", "readme_is_tidy", "--nocapture"], 0x7ffd /* 40 vars */ <unfinished ...>
100   <... clone3 resumed> => {parent_tid=[200]}, 88) = 200
200   <... execve resumed>) = 0
200   openat(AT_FDCWD</w/repo/apps/reseetz>, "../../README.md", O_RDONLY|O_CLOEXEC) = 3</w/repo/README.md>
200   clone3({flags=CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD, child_tid=0x7f, parent_tid=0x7f, exit_signal=0, stack=0x7f, stack_size=0x200000, tls=0x7f} => {parent_tid=[201]}, 88) = 201
201   statx(AT_FDCWD</w/repo/apps/reseetz>, "/w/repo/docs/ci.md", AT_STATX_SYNC_AS_STAT, STATX_ALL, 0x7f) = -1 ENOENT (No such file or directory)
201   newfstatat(AT_FDCWD</w/repo/apps/reseetz>, "../../docs", {st_mode=S_IFDIR|0755, st_size=4096, ...}, 0) = 0
201   openat(AT_FDCWD</w/repo/apps/reseetz>, "/w/repo/target/ci/build/out.txt", O_RDONLY) = 4</w/repo/target/ci/build/out.txt>
201   openat(5</w/repo/scripts>, "ci/changes.sh", O_RDONLY) = -1 EACCES (Permission denied)
201   fork() = 300
300   execve("/usr/bin/git", ["git", "ls-files"], 0x7ffd /* 40 vars */) = 0
300   openat(AT_FDCWD</w/repo>, ".git/index", O_RDONLY) = 3</w/repo/.git/index>
300   access("/w/repo/gen/out", F_OK) = -1 ENOENT (No such file or directory)
300   readlink("/w/repo/x\"y", 0x7f, 4096) = -1 EINVAL (Invalid argument)
200   openat(AT_FDCWD</w/repo/apps/reseetz>, "/etc/hosts", O_RDONLY) = 3</etc/hosts>
200   +++ exited with 0 +++
--- SIGCHLD {si_signo=SIGCHLD} ---
"#;

    fn reads(trace: &Trace) -> Vec<(String, Access)> {
        trace.reads().into_iter().map(|t| (t.path, t.access)).collect()
    }

    #[test]
    fn a_log_gives_each_test_its_repository_reads() {
        let trace = parse(LOG, ROOT);
        assert_eq!(trace.tests(), BTreeSet::from(["e2e::readme_is_tidy"]));
        let want = [
            ("README.md", Access::Open),
            ("docs", Access::Probe),
            ("docs/ci.md", Access::Probe),
            ("gen/out", Access::Probe),
            ("scripts/ci/changes.sh", Access::Open),
            ("x\"y", Access::Probe),
        ]
        .map(|(p, a)| (p.to_owned(), a));
        assert_eq!(reads(&trace), want);
        assert!(trace.reads().iter().all(|t| t.tests == BTreeSet::from(["e2e::readme_is_tidy".to_owned()])));
    }

    #[test]
    fn a_line_is_read_whatever_order_the_parent_shows_up_in() {
        // The thread's read comes before the line that makes 200 its parent.
        let log = "201   openat(AT_FDCWD</w/repo>, \"README.md\", O_RDONLY) = 3</w/repo/README.md>\n\
                   200   execve(\"/t/deps/unit-ff\", [\"/t/deps/unit-ff\", \"--exact\", \"m::t\"], 0x0 /* 1 var */) = 0\n\
                   200   clone(child_stack=0x7f, flags=CLONE_VM) = 201\n";
        let trace = parse(log, ROOT);
        assert_eq!(reads(&trace), [("README.md".to_owned(), Access::Open)]);
        assert_eq!(trace.tests(), BTreeSet::from(["unit::m::t"]));
    }

    #[test]
    fn a_relinked_test_binary_outside_deps_is_still_a_test() {
        // Regression: nextest relinked unit-test binaries under build/<crate>/<hash>/out/
        // after Rust 1.100.1, and the Reads workflow then found no test at all.
        let line = "execve(\"/w/target/ci/build/reseetz-tls/ce9d/out/reseetz_tls-ce9d\", [\"/w/target/ci/build/reseetz-tls/ce9d/out/reseetz_tls-ce9d\", \"--exact\", \"keyfile::tests::a_mode\", \"--nocapture\"], 0x0) = 0";
        assert_eq!(test_name(line).as_deref(), Some("reseetz_tls::keyfile::tests::a_mode"));
    }

    #[test]
    fn only_tests_execs_start_a_test() {
        assert_eq!(test_name("execve(\"/t/deps/e2e-ab\", [\"e2e\", \"--list\"], 0x0) = 0"), None);
        assert_eq!(test_name("execve(\"/usr/bin/cargo\", [\"cargo\", \"--exact\", \"x\"], 0x0) = 0"), None);
        assert_eq!(test_name("execve(\"/t/deps/e2e\", [\"e2e\", \"--exact\", \"x\"], 0x0) = 0").as_deref(), Some("e2e::x"));
        // Nextest can relink a test binary under build/<crate>/<hash>/out/ (seen from 1.100.1):
        // --exact still says it is a test.
        assert_eq!(
            test_name(
                "execve(\"/t/ci/build/reseetz_tls-ce9d/out/reseetz_tls-ce9d\", [\"reseetz_tls-ce9d\", \"--exact\", \"m::t\"], 0x0) = 0"
            )
            .as_deref(),
            Some("reseetz_tls::m::t")
        );
        assert_eq!(quoted_path("AT_FDCWD, \"rel\", O_RDONLY"), None);
        assert_eq!(quoted_path("AT_FDCWD</a/b>, \"../c\", O_RDONLY").as_deref(), Some("/a/c"));
        assert_eq!(quoted_path("3</a>, \"\", AT_EMPTY_PATH"), None);
        assert_eq!(normal("/a/../../b/./c/"), "/b/c");
    }

    fn traced(path: &str, access: Access) -> Traced {
        Traced { path: path.to_owned(), access, tests: BTreeSet::from(["e2e::t".to_owned()]) }
    }

    fn sorted(paths: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = paths.iter().map(|&s| s.to_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn the_audit_finds_skippable_and_undeclared_reads() {
        let tracked = sorted(&["README.md", "apps/reseetz/src/main.rs", "docs/a.md", "docs/benchmarks.md", "sql/x.sql"]);
        let declared = [Read { source: "e.rs".to_owned(), line: 1, input: Input::Path("docs/benchmarks.md".to_owned()) }];
        let trace = [
            traced("README.md", Access::Open),          // tracked, Rust, undeclared
            traced("docs", Access::Probe),              // a directory stat'ed on the way: nothing
            traced("docs/a.md", Access::Open),          // a change to it skips the reader
            traced("docs/benchmarks.md", Access::Open), // declared
            traced("docs/new.md", Access::Probe),       // not there yet, and skippable
            traced("sql", Access::Open),                // walked whole: its files count
            traced("gen/out/index.html", Access::Open), // accepted
        ];
        let got: Vec<String> = audit(&checkout_rules(), &trace, &declared, &tracked, &["gen/out".to_owned()]).iter().map(render).collect();
        assert_eq!(
            got,
            [
                "undeclared README.md: read by e2e::t",
                "skippable docs/a.md: read by e2e::t",
                "skippable docs/new.md: read by e2e::t",
                "undeclared sql: read by e2e::t",
            ]
        );
    }

    /// The owner's case on #107: a test walks a directory, and a file added to it later is an
    /// input that a trace of today's run never opened.
    #[test]
    fn a_walked_directory_counts_a_file_not_there_yet() {
        let tracked = sorted(&["docs/a.md"]);
        let mut t = traced("docs", Access::Open);
        t.tests.insert("e2e::u".to_owned());
        let found = audit(&checkout_rules(), &[t], &[], &tracked, &[]);
        assert_eq!(found.iter().map(render).collect::<Vec<_>>(), ["skippable docs (a change to docs/a.md): read by e2e::t and 1 more"]);
        let tracked = sorted(&["docs/benchmarks.md"]);
        let found = audit(&checkout_rules(), &[traced("docs", Access::Open)], &[], &tracked, &[]);
        assert_eq!(found[0].problem, Problem::Skippable(format!("docs/{}", crate::reads::NEW_FILE)));
    }

    #[test]
    fn declarations_cover_paths_below_and_above() {
        let dir = Input::Path("crates/".to_owned());
        assert!(declares(&dir, "crates") && declares(&dir, "crates/a/src/lib.rs"));
        assert!(!declares(&dir, "cratesx/a"));
        let file = Input::Path("apps/reseetz/tests/e2e.rs".to_owned());
        assert!(declares(&file, "apps") && declares(&file, "apps/reseetz") && !declares(&file, "apps/rbx"));
        let prefix = Input::Prefix("docs/bench".to_owned());
        assert!(declares(&prefix, "docs/benchmarks.md") && declares(&prefix, "docs") && !declares(&prefix, "doc"));
    }

    mod props {
        use super::super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        /// The parser never panics on a torn or garbled log, and every path it keeps is inside the
        /// root, relative, and not build output or git's.
        #[test]
        fn parse_never_panics_and_keeps_only_repository_paths() {
            let part = gens::constant_from(vec![
                "100 ",
                "200 ",
                "execve(\"/t/deps/e2e-ab\", [\"e2e\", \"--exact\", \"t\"]",
                "clone3(",
                "<... clone3 resumed>",
                "openat(",
                "statx(",
                "AT_FDCWD</w/repo>, ",
                "\"",
                "../",
                "/w/repo/",
                "target/",
                ".git/",
                "a",
                ") = ",
                "200",
                "3</w/repo/b>",
                "<",
                ">",
                "\\",
                "\n",
                "é",
            ]);
            property(gens::vec(part, 0..=32), |_cx, parts: Vec<&str>| {
                let log = parts.concat();
                for t in parse(&log, "/w/repo").reads() {
                    let p = &t.path;
                    prop_assert!(!p.is_empty() && !p.starts_with('/'), "{p:?} from {log:?}");
                    prop_assert!(!p.split('/').any(|c| c == ".." || c == "." || c == "target" || c == ".git"), "{p:?} from {log:?}");
                }
            })
            .check();
        }
    }
}
