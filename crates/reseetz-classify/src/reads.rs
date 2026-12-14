//! Repository files that code reads at run time or compiles in, and whether a change to each one
//! runs the code that reads it.
//!
//! A test that reads `docs/x.md` passes on the commit that adds it. If `docs/` can skip the Rust
//! jobs, a later pull request that changes only `docs/x.md` skips the test and stays green while
//! main goes red. The audit finds such reads before that: it scans every tracked Rust source (all
//! workspaces in the repository) for the forms below, adds the reads
//! declared in `ci/runtime-reads.txt`, and reports each read whose path a change could skip.
//!
//! - `repo_file("p")`, `repo_root().join("p")`: `p` from the repository root;
//!   `repo_file(&format!("p/{x}"))` reads `p/<each x>` when a `for x in [..]` just above lists them,
//!   and everything under `p/` otherwise.
//! - `include_str!` / `include_bytes!`: from the source file's directory; a `concat!` with more
//!   parts reads everything under its first part.
//! - a `concat!` of the manifest dir (`env!`) and `"/p"`, and `.join("p")` in a file that reads
//!   `CARGO_MANIFEST_DIR`: `p` from the crate's directory.
//!
//! A path that is a directory is read whole: a new file in it counts, so the audit also checks a
//! file that doesn't exist yet. Reads through a variable (`root.join(dir)`) aren't found; declare
//! them. [`crate::trace`] checks what this scan misses against the reads of a real test run.

use crate::rules::Rules;

/// The declarations: one path per line (a directory ends in `/`), `#` comments. A line `!path`
/// instead accepts that a change to `path` (or anything under it) skips its readers, with the
/// reason in its comment: a generated directory, say, that no pull request changes.
pub const DECLARED: &str = "ci/runtime-reads.txt";

/// What a read covers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Input {
    /// One path from the root: a file, or a directory read whole.
    Path(String),
    /// Every path that starts with this.
    Prefix(String),
}

/// One read: who reads (`source:line`) and what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Read {
    pub source: String,
    pub line: usize,
    pub input: Input,
}

/// A read a change could skip: a change to `path` runs no job that runs the reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub read: Read,
    pub path: String,
}

/// `base` joined with a relative `rel`, `.` and `..` resolved; `None` if it climbs out of the root.
pub(crate) fn join(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    let mut out = parts.join("/");
    if rel.ends_with('/') && !out.is_empty() {
        out.push('/');
    }
    Some(out)
}

/// The string literal at the start of `s` (after `&` and spaces), and the text after it. Handles
/// `\"` and `\\`; other escapes are kept as written (paths don't use them).
pub(crate) fn literal(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start_matches(|c: char| c == '&' || c.is_whitespace());
    let body = s.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = body.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &body[i + 1..])),
            '\\' => match chars.next() {
                Some((_, e @ ('"' | '\\'))) => out.push(e),
                Some((_, e)) => {
                    out.push('\\');
                    out.push(e);
                }
                None => return None,
            },
            c => out.push(c),
        }
    }
    None
}

/// The names a `for <var> in [..]` lists, on one of the `above` lines nearest the end.
fn loop_values(above: &[&str], var: &str) -> Option<Vec<String>> {
    let head = format!("for {var} in [");
    let line = above.iter().rev().take(10).find(|l| l.contains(&head))?;
    let mut rest = &line[line.find(&head)? + head.len()..];
    let mut out = Vec::new();
    while let Some((lit, after)) = literal(rest) {
        out.push(lit);
        rest = after.trim_start().strip_prefix(',').unwrap_or(after);
        if rest.trim_start().starts_with(']') {
            break;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// What the argument at the start of `arg` reads, relative to `base`: a literal, or a
/// `format!("p{x}s")` whose `x` a nearby `for` loop lists.
fn argument(arg: &str, base: &str, above: &[&str]) -> Vec<Input> {
    if let Some((lit, _)) = literal(arg) {
        return join(base, &lit).map(Input::Path).into_iter().collect();
    }
    let arg = arg.trim_start_matches(|c: char| c == '&' || c.is_whitespace());
    let Some((fmt, _)) = arg.strip_prefix("format!(").and_then(literal) else { return Vec::new() };
    let Some((head, rest)) = fmt.split_once('{') else { return join(base, &fmt).map(Input::Path).into_iter().collect() };
    let Some((var, tail)) = rest.split_once('}') else { return Vec::new() };
    if !tail.contains('{')
        && let Some(values) = loop_values(above, var)
    {
        return values.iter().filter_map(|v| join(base, &format!("{head}{v}{tail}"))).map(Input::Path).collect();
    }
    join(base, head).map(Input::Prefix).into_iter().collect()
}

/// The directory of a path (`""` at the root).
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// Every read in one Rust source: `source` is its path from the root, `krate` its crate's
/// directory (the nearest directory above it with a Cargo.toml).
pub fn scan(source: &str, krate: &str, text: &str) -> Vec<Read> {
    let lines: Vec<&str> = text.lines().collect();
    let reads_manifest_dir = text.contains("\"CARGO_MANIFEST_DIR\"");
    let mut out = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        let above = &lines[..n];
        // The root itself is where paths start, not a read (`repo_root()` is `<crate>/../..`).
        let mut push = |inputs: Vec<Input>| {
            let inputs = inputs.into_iter().filter(|i| !matches!(i, Input::Path(p) | Input::Prefix(p) if p.is_empty()));
            out.extend(inputs.map(|input| Read { source: source.to_owned(), line: n + 1, input }));
        };
        for needle in ["repo_file(", "repo_root().join("] {
            for (at, _) in line.match_indices(needle) {
                push(argument(&line[at + needle.len()..], "", above));
            }
        }
        for needle in ["include_str!(", "include_bytes!("] {
            for (at, _) in line.match_indices(needle) {
                let arg = &line[at + needle.len()..];
                let base = parent(source);
                if let Some(parts) = arg.trim_start().strip_prefix("concat!(") {
                    let Some((first, rest)) = literal(parts) else { continue };
                    let whole = rest.trim_start().starts_with(')');
                    push(join(base, &first).map(if whole { Input::Path } else { Input::Prefix }).into_iter().collect());
                } else {
                    push(argument(arg, base, above));
                }
            }
        }
        let env = "concat!(env!(\"CARGO_MANIFEST_DIR\"),";
        for (at, _) in line.match_indices(env) {
            if let Some((lit, rest)) = literal(&line[at + env.len()..]) {
                let whole = rest.trim_start().starts_with(')');
                let rel = lit.trim_start_matches('/');
                push(join(krate, rel).map(if whole { Input::Path } else { Input::Prefix }).into_iter().collect());
            }
        }
        if reads_manifest_dir {
            for (at, _) in line.match_indices(".join(") {
                if line[..at].ends_with("repo_root()") {
                    continue;
                }
                if let Some((lit, _)) = literal(&line[at + ".join(".len()..]) {
                    push(join(krate, &lit).map(Input::Path).into_iter().collect());
                }
            }
        }
    }
    out
}

/// The reads declared in `text` (the contents of [`DECLARED`]).
pub fn declared(text: &str) -> Vec<Read> {
    text.lines()
        .enumerate()
        .filter_map(|(n, l)| {
            let path = l.split('#').next().unwrap_or("").trim();
            (!path.is_empty() && !path.starts_with('!')).then(|| Read {
                source: DECLARED.to_owned(),
                line: n + 1,
                input: Input::Path(path.to_owned()),
            })
        })
        .collect()
}

/// The paths [`DECLARED`] accepts as skippable (its `!path` lines).
pub fn accepted(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.split('#').next()?.trim().strip_prefix('!').map(|p| p.trim().to_owned())).collect()
}

/// Whether `path` is an accepted path or under one.
pub(crate) fn is_accepted(path: &str, accepted: &[String]) -> bool {
    accepted.iter().any(|a| path == a.trim_end_matches('/') || path.starts_with(&format!("{}/", a.trim_end_matches('/'))))
}

/// A name no tracked file has: stands for a file added to a directory a test reads whole.
pub const NEW_FILE: &str = "reseetz-classify-new-file";

/// The paths a change to which must rerun the reader of `input`: the tracked ones it covers, and
/// for a directory or prefix, a file not yet there.
pub fn covered(input: &Input, tracked: &[String]) -> Vec<String> {
    let under = |prefix: &str| tracked.iter().filter(|t| t.starts_with(prefix)).cloned().collect::<Vec<_>>();
    match input {
        Input::Path(p) if tracked.iter().any(|t| t == p) => vec![p.clone()],
        Input::Path(p) => {
            let dir = if p.ends_with('/') || p.is_empty() { p.clone() } else { format!("{p}/") };
            let mut out = under(&dir);
            if out.is_empty() {
                // Not there yet (or generated): whoever adds it must run the reader.
                return vec![p.trim_end_matches('/').to_owned()];
            }
            out.push(format!("{dir}{NEW_FILE}"));
            out
        }
        Input::Prefix(p) => {
            let mut out = under(p);
            out.push(format!("{p}{NEW_FILE}"));
            out
        }
    }
}

/// Every read whose covered paths a change could skip: all tests run in the Rust jobs, so a path
/// is safe when a change to it runs them.
pub fn audit(rules: &Rules, reads: &[Read], tracked: &[String], accepted: &[String]) -> Vec<Finding> {
    let mut out = Vec::new();
    for read in reads {
        for path in covered(&read.input, tracked) {
            if rules.not_rust(&path) && !is_accepted(&path, accepted) {
                out.push(Finding { read: read.clone(), path });
            }
        }
    }
    out
}

/// The crate directory of a tracked source: the nearest directory above it with a tracked
/// Cargo.toml (`""` for the root).
pub fn crate_of<'a>(source: &'a str, tracked: &[String]) -> &'a str {
    let mut dir = parent(source);
    loop {
        let manifest = if dir.is_empty() { "Cargo.toml".to_owned() } else { format!("{dir}/Cargo.toml") };
        if dir.is_empty() || tracked.binary_search(&manifest).is_ok() {
            return dir;
        }
        dir = parent(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::checkout_rules;

    fn paths(reads: &[Read]) -> Vec<(usize, Input)> {
        reads.iter().map(|r| (r.line, r.input.clone())).collect()
    }

    fn p(s: &str) -> Input {
        Input::Path(s.to_owned())
    }

    fn prefix(s: &str) -> Input {
        Input::Prefix(s.to_owned())
    }

    #[test]
    fn finds_repo_file_and_repo_root_reads() {
        let src = "let a = repo_file(\"docs/benchmarks.md\");\n\
                   let b = repo_root().join(\"scripts/release\").join(name);\n\
                   let c = repo_file(file);\n";
        assert_eq!(
            paths(&scan("apps/reseetz/tests/e2e.rs", "apps/reseetz", src)),
            [(1, p("docs/benchmarks.md")), (2, p("scripts/release"))]
        );
    }

    #[test]
    fn a_format_reads_what_its_loop_lists_or_everything_under_its_head() {
        let src = "for wf in [\"a.yml\", \"b.yml\"] {\n\
                   \x20   let text = repo_file(&format!(\".github/workflows/{wf}\"));\n\
                   }\n\
                   let d = repo_file(&format!(\"docs/{name}.md\"));\n";
        assert_eq!(
            paths(&scan("e.rs", "", src)),
            [(2, p(".github/workflows/a.yml")), (2, p(".github/workflows/b.yml")), (4, prefix("docs/"))]
        );
    }

    #[test]
    fn includes_resolve_from_the_source_file() {
        let src = "up: include_str!(concat!(\"../migrations/\", $file, \".up.sql\")),\n\
                   const S: &str = include_str!(\"../data/x.md\");\n\
                   const T: &[u8] = include_bytes!(concat!(\"data/\", \"a.bin\"));\n";
        assert_eq!(
            paths(&scan("crates/reseetz-db/src/migrate.rs", "crates/reseetz-db", src)),
            [
                (1, prefix("crates/reseetz-db/migrations/")),
                (2, p("crates/reseetz-db/data/x.md")),
                (3, prefix("crates/reseetz-db/src/data/"))
            ]
        );
    }

    /// The form simee's scan missed: a `concat!` of the manifest dir and a path that climbs out.
    #[test]
    fn manifest_dir_paths_resolve_from_the_crate() {
        let src = "let p = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../docs/corpus.yaml\");\n\
                   let dir = std::env::var_os(\"CARGO_MANIFEST_DIR\").unwrap();\n\
                   let g = edges(&Path::new(&dir).join(\"src\"));\n";
        assert_eq!(
            paths(&scan("crates/reseetz-core/src/lib.rs", "crates/reseetz-core", src)),
            [(1, p("docs/corpus.yaml")), (3, p("crates/reseetz-core/src"))]
        );
        // Without the manifest dir, `.join` is someone else's path (a scratch directory).
        assert_eq!(scan("x.rs", "", "dir.join(\"docs/ci.md\")"), []);
    }

    #[test]
    fn literals_and_joins() {
        assert_eq!(literal(" &\"a\\\"b\" rest"), Some(("a\"b".to_owned(), " rest")));
        assert_eq!(literal("x"), None);
        assert_eq!(literal("\"open"), None);
        assert_eq!(join("apps/reseetz", "../../README.md").as_deref(), Some("README.md"));
        assert_eq!(join("apps/reseetz/src", "./data/"), Some("apps/reseetz/src/data/".to_owned()));
        assert_eq!(join("", "../x"), None);
    }

    #[test]
    fn declarations_skip_comments_and_blanks() {
        let text = "# header\n\ncrates/   # walked by a test\nui/src/\n!gen/out  # generated\n";
        assert_eq!(paths(&declared(text)), [(3, p("crates/")), (4, p("ui/src/"))]);
        assert_eq!(accepted(text), ["gen/out"]);
        let reads = scan("b.rs", "", "repo_root().join(\"docs/gen/out\"); repo_file(\"docs/gen/outer\");");
        let t = tracked(&["docs/gen/out/a.md", "docs/gen/outer"]);
        let found = audit(&checkout_rules(), &reads, &t, &["docs/gen/out/".to_owned()]);
        assert_eq!(found.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["docs/gen/outer"]);
    }

    fn tracked(paths: &[&str]) -> Vec<String> {
        let mut v: Vec<String> = paths.iter().map(|&s| s.to_owned()).collect();
        v.sort();
        v
    }

    /// A walked directory is the input, not only the files in it today: a file added to it must
    /// rerun the reader too.
    #[test]
    fn a_new_file_in_a_walked_directory_counts() {
        let t = tracked(&["docs/a.md", "docs/benchmarks.md", "src/lib.rs"]);
        let reads = scan("tests/t.rs", "", "let x = repo_root().join(\"docs\");");
        let skipped: Vec<String> = audit(&checkout_rules(), &reads, &t, &[]).into_iter().map(|f| f.path).collect();
        assert_eq!(skipped, ["docs/a.md".to_owned(), format!("docs/{NEW_FILE}")]);
    }

    /// Reading another crate's files is a run-time input though the reader doesn't depend on that
    /// crate: a change there must still run it (today: every crate's files run the Rust jobs).
    #[test]
    fn a_file_in_a_crate_the_reader_does_not_depend_on_counts() {
        let t = tracked(&["crates/a/Cargo.toml", "crates/b/Cargo.toml", "crates/b/corpus/x.yaml"]);
        let src = "let c = concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../b/corpus\");";
        let reads = scan("crates/a/tests/t.rs", crate_of("crates/a/tests/t.rs", &t), src);
        assert_eq!(paths(&reads), [(1, p("crates/b/corpus"))]);
        assert_eq!(covered(&reads[0].input, &t), ["crates/b/corpus/x.yaml".to_owned(), format!("crates/b/corpus/{NEW_FILE}")]);
        assert_eq!(audit(&checkout_rules(), &reads, &t, &[]), []);
    }

    #[test]
    fn a_read_of_a_skippable_file_is_a_finding() {
        let t = tracked(&[".github/workflows/hosts.yml", "README.md"]);
        let reads = scan("e.rs", "", "repo_file(\".github/workflows/hosts.yml\"); repo_file(\"README.md\");");
        let found = audit(&checkout_rules(), &reads, &t, &[]);
        assert_eq!(found.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), [".github/workflows/hosts.yml"]);
        // A path not there yet: whoever adds it runs the reader only if it can't be skipped.
        assert_eq!(covered(&p("docs/new.md"), &t), ["docs/new.md"]);
    }

    #[test]
    fn crate_of_is_the_nearest_manifest() {
        let t = tracked(&["Cargo.toml", "apps/reseetz/Cargo.toml", "ui/Cargo.toml"]);
        assert_eq!(crate_of("apps/reseetz/tests/e2e.rs", &t), "apps/reseetz");
        assert_eq!(crate_of("ui/src/main.rs", &t), "ui");
        assert_eq!(crate_of("tools/x/src/main.rs", &t), "");
    }

    mod props {
        use super::super::*;
        use tear_pbt::prelude::*;
        use tear_pbt::property;

        /// The scanner never panics on arbitrary text, and every path it returns stays inside the
        /// repository (no `..`, no leading `/`).
        #[test]
        fn scan_never_panics_and_stays_inside() {
            let part = gens::constant_from(vec![
                "repo_file(",
                "repo_root().join(",
                "include_str!(",
                "concat!(",
                "format!(",
                "\"",
                "../",
                "{x}",
                "for x in [",
                "]",
                ",",
                "\\",
                "a/",
                ")",
                "\n",
                "\"CARGO_MANIFEST_DIR\"",
                ".join(",
                "é",
            ]);
            property(gens::vec(part, 0..=24), |_cx, parts: Vec<&str>| {
                let text = parts.concat();
                for read in scan("crates/a/src/lib.rs", "crates/a", &text) {
                    let (Input::Path(p) | Input::Prefix(p)) = &read.input;
                    prop_assert!(!p.starts_with('/') && !p.split('/').any(|c| c == ".."), "{p:?} from {text:?}");
                }
            })
            .check();
        }
    }
}
