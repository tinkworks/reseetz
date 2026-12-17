//! `reseetz-classify`: which CI jobs a change needs, each job's inputs, and the run-time read audit.
//!
//!   reseetz-classify [--root DIR] classify < paths   # rust=…, tla=…, loom=…, kani=… for a path list
//!   reseetz-classify [--root DIR] needs < paths      # `path<TAB>checks` for each path (ci/paths.txt)
//!   reseetz-classify [--root DIR] event EVENT        # what a CI event runs (pull request, push, dispatch)
//!   reseetz-classify [--root DIR] inputs [JOB]       # `job<TAB>path` per input, or JOB's paths
//!   reseetz-classify [--root DIR] audit [--report]   # reads a change could skip; exit 1 on any
//!   reseetz-classify [--root DIR] trace LOG [--report]  # an strace log's reads the audit missed
//!   reseetz-classify trace --syscalls                 # the syscalls to trace, for `strace -e trace=`
//!
//! `--root` defaults to the current directory's checkout.

use reseetz_classify::{audit_checkout, event, git, inputs, rules};
use std::io::{BufRead as _, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: reseetz-classify [--root DIR] (classify | needs | event EVENT | inputs [JOB] | audit [--report] | trace (LOG [--report] | --syscalls))";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("reseetz-classify: {e}");
            ExitCode::from(2)
        }
    }
}

fn run(mut args: Vec<String>) -> Result<ExitCode, String> {
    let root = if args.first().is_some_and(|a| a == "--root") {
        let dir = args.get(1).cloned().ok_or(USAGE)?;
        args.drain(..2);
        PathBuf::from(dir)
    } else {
        PathBuf::from(git::git(std::path::Path::new("."), &["rev-parse", "--show-toplevel"])?.trim())
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["classify"] => {
            let mut paths = String::new();
            std::io::stdin().read_to_string(&mut paths).map_err(|e| format!("stdin: {e}"))?;
            print!("{}", rules::classify(&root, paths.lines())?.render());
        }
        ["needs"] => {
            let rules = rules::Rules::load(&root)?;
            let mut paths = String::new();
            std::io::stdin().read_to_string(&mut paths).map_err(|e| format!("stdin: {e}"))?;
            for path in paths.lines() {
                if path.is_empty() {
                    continue;
                }
                let words: Vec<&str> = rules.needs(path).iter().map(String::as_str).filter(|c| *c != "-").collect();
                println!("{path}\t{}", words.join(" "));
            }
        }
        ["event", name] => print!("{}", event::decide(&root, name)?.render()),
        ["inputs", job @ ..] if job.len() <= 1 => {
            for (j, path) in inputs(&rules::Rules::load(&root)?, &root, &git::tracked(&root)?) {
                match job.first() {
                    Some(want) if *want == j => println!("{path}"),
                    Some(_) => {}
                    None => println!("{j}\t{path}"),
                }
            }
        }
        ["audit", flags @ ..] if flags.is_empty() || flags == ["--report"] => {
            let (all, findings) = audit_checkout(&root)?;
            println!("{} reads checked", all.len());
            for f in &findings {
                println!("{}:{}: reads {}, and a change to it runs no job that runs this code", f.read.source, f.read.line, f.path);
            }
            if !findings.is_empty() && flags.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        ["trace", "--syscalls"] => println!("{}", reseetz_classify::trace::SYSCALLS),
        ["trace", log, flags @ ..] if flags.is_empty() || flags == ["--report"] => {
            let found = trace(&root, Path::new(log))?;
            if !found && flags.is_empty() {
                return Ok(ExitCode::FAILURE);
            }
        }
        _ => return Err(USAGE.to_owned()),
    }
    Ok(ExitCode::SUCCESS)
}

/// Prints the report on an strace log (`trace::SYSCALLS`, `-f -y`) of a test run in the checkout
/// at `root`; `Ok(false)` when it has findings. A log in which no test ran is an error: the run
/// failed to start, or strace traced the wrong command.
fn trace(root: &Path, log: &Path) -> Result<bool, String> {
    let root = std::fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let root = root.to_str().ok_or("the root is not UTF-8")?.trim_end_matches('/').to_owned();
    let mut trace = reseetz_classify::trace::Trace::default();
    let pass = |f: &mut dyn FnMut(&str)| -> Result<(), String> {
        let file = std::fs::File::open(log).map_err(|e| format!("{}: {e}", log.display()))?;
        for line in std::io::BufReader::new(file).split(b'\n') {
            f(&String::from_utf8_lossy(&line.map_err(|e| format!("{}: {e}", log.display()))?));
        }
        Ok(())
    };
    pass(&mut |l| trace.learn(l))?;
    pass(&mut |l| trace.record(l, &root))?;
    let tests = trace.tests().len();
    if tests == 0 {
        return Err(format!("{}: no test ran under the trace", log.display()));
    }
    let traced = trace.reads();
    let (reads, _) = audit_checkout(Path::new(&root))?;
    let tracked = git::tracked(Path::new(&root))?;
    let text = std::fs::read_to_string(Path::new(&root).join(reseetz_classify::reads::DECLARED)).unwrap_or_default();
    let rules = rules::Rules::load(Path::new(&root))?;
    let findings = reseetz_classify::trace::audit(&rules, &traced, &reads, &tracked, &reseetz_classify::reads::accepted(&text));
    println!("{tests} tests traced, {} repository paths read, {} findings", traced.len(), findings.len());
    for f in &findings {
        println!("{}", reseetz_classify::trace::render(f));
    }
    Ok(findings.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> String {
        let dir = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
        std::path::absolute(std::path::Path::new(&dir).join("../..")).expect("absolute").display().to_string()
    }

    fn args(a: &[&str]) -> Vec<String> {
        let mut v = vec!["--root".to_owned(), root()];
        v.extend(a.iter().map(|&s| s.to_owned()));
        v
    }

    #[test]
    fn commands_run_and_bad_ones_print_usage() {
        assert_eq!(run(args(&["audit"])), Ok(ExitCode::SUCCESS));
        assert_eq!(run(args(&["audit", "--report"])), Ok(ExitCode::SUCCESS));
        assert_eq!(run(args(&["event", "schedule"])), Ok(ExitCode::SUCCESS));
        assert_eq!(run(args(&["inputs", "tla"])), Ok(ExitCode::SUCCESS));
        assert_eq!(run(args(&["audit", "--fix"])), Err(USAGE.to_owned()));
        assert_eq!(run(args(&["inputs", "a", "b"])), Err(USAGE.to_owned()));
        assert_eq!(run(vec!["--root".to_owned()]), Err(USAGE.to_owned()));
    }

    /// `trace` exits 1 on a finding unless `--report`, and refuses a log in which no test ran.
    /// Not on Windows: strace logs hold Unix paths, and this one names the real checkout.
    #[cfg(not(windows))]
    #[test]
    fn trace_reports_a_logs_findings() {
        let scratch = reseetz_testkit::Scratch::new("classify-trace");
        let repo = std::fs::canonicalize(root()).expect("canonical root");
        let log = |name: &str, path: &str| {
            let file = scratch.path().join(name);
            let text = format!(
                "7 execve(\"/t/deps/e2e-ab\", [\"e2e\", \"--exact\", \"t\"], 0x0) = 0\n7 openat(AT_FDCWD, \"{}/{path}\", O_RDONLY) = 3\n",
                repo.display()
            );
            std::fs::write(&file, text).expect("write the log");
            file.display().to_string()
        };
        let skippable = log("skippable.txt", "docs/ci.md");
        assert_eq!(run(args(&["trace", &skippable])), Ok(ExitCode::FAILURE));
        assert_eq!(run(args(&["trace", &skippable, "--report"])), Ok(ExitCode::SUCCESS));
        assert_eq!(run(args(&["trace", &log("declared.txt", "docs/benchmarks.md")])), Ok(ExitCode::SUCCESS));
        let empty = scratch.path().join("empty.txt");
        std::fs::write(&empty, "1 openat(AT_FDCWD, \"/x\", O_RDONLY) = 3\n").expect("write the log");
        assert!(run(args(&["trace", &empty.display().to_string()])).is_err_and(|e| e.contains("no test ran")));
        assert_eq!(run(args(&["trace", "--syscalls"])), Ok(ExitCode::SUCCESS));
    }
}
