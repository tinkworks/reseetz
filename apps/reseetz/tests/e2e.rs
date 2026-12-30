//! End-to-end: the built binary against a stand-in provider, and the checks of the repository's own
//! files and scripts. One test binary for the whole suite (each `tests/*.rs` file links its own
//! binary, so they're kept together).
#![expect(clippy::disallowed_methods, reason = "end-to-end tests drive the built binary and the scripts as child processes")]

// The tests of the built proxy, the only users of these, are Unix-only: `reseetz proxy` refuses to
// start elsewhere.
#[cfg(unix)]
use {
    reseetz_server::ServeOptions,
    serde_json::Value,
    std::{net::SocketAddr, time::Duration},
    tokio::{net::TcpListener, sync::oneshot},
};

// docs/benchmarks.md is the one source of published numbers (AGENTS.md, "Benchmarks and public
// docs"): every measured row is dated, names a known machine and a command, and the README only
// quotes rows that exist.
fn repo_file(path: &str) -> String {
    let full = repo_root().join(path);
    std::fs::read_to_string(&full).unwrap_or_else(|e| panic!("{}: {e}", full.display()))
}

/// The checkout this test runs in, read at run time. A path baked in with `env!` names the
/// checkout that compiled the binary, which a reused or seeded worktree can leave stale
/// (docs/development.md, "Working in several worktrees").
fn repo_root() -> std::path::PathBuf {
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR");
    // Absolute: Bazel sets a path relative to the test's directory, and the release tests change it.
    std::path::absolute(&manifest).expect("an absolute manifest dir").join("../..")
}

fn rust_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "target" && name != "node_modules" {
                rust_sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") && name != "build.rs" {
            out.push(path);
        }
    }
}

// strip:bazel begin
/// The Bazel build (docs/bazel.md) names every crate and the toolchain a second time.
#[test]
fn bazel_names_every_crate_and_the_pinned_toolchain() {
    let module = repo_file("MODULE.bazel");
    let root = repo_file("BUILD.bazel");
    let mut crates = vec!["apps/reseetz".to_string()];
    for entry in std::fs::read_dir(repo_root().join("crates")).expect("read crates/").flatten() {
        if entry.path().join("Cargo.toml").is_file() {
            crates.push(format!("crates/{}", entry.file_name().to_string_lossy()));
        }
    }
    for krate in crates {
        assert!(module.contains(&format!("\"//{krate}:Cargo.toml\"")), "MODULE.bazel: no manifest for {krate}");
        assert!(root.contains(&format!("\"//{krate}:repo_files\"")), "BUILD.bazel: no repo_files for {krate}");
    }
    let toolchain = repo_file("rust-toolchain.toml");
    let channel = toolchain.lines().find(|l| l.starts_with("channel")).and_then(|l| l.split('"').nth(1)).expect("a channel");
    assert!(module.contains(&format!("versions = [\"{channel}\"]")), "MODULE.bazel: toolchain isn't {channel}");
}
// strip:bazel end

/// Lines in `source` (at `depth` directories below its crate root) whose `include_str!` or
/// `include_bytes!` path climbs out of the crate. `cargo package` leaves such files out, so the
/// crate can't be published (README "Releases → crates.io").
fn includes_outside_crate(source: &str, depth: usize) -> Vec<usize> {
    let mut hits = Vec::new();
    for (i, line) in source.lines().enumerate() {
        for mac in ["include_str!(", "include_bytes!("] {
            let Some(path) = line.split(mac).nth(1).and_then(|r| r.split('"').nth(1)) else { continue };
            let mut level = depth;
            for part in path.split('/') {
                match part {
                    ".." => {
                        let Some(up) = level.checked_sub(1) else {
                            hits.push(i + 1);
                            break;
                        };
                        level = up;
                    }
                    "" | "." => {}
                    _ => level += 1,
                }
            }
        }
    }
    hits
}

#[test]
fn no_crate_embeds_files_from_outside_its_directory() {
    let root = repo_root();
    let mut hits = Vec::new();
    let mut crates = 0;
    for group in ["apps", "crates"] {
        for entry in std::fs::read_dir(root.join(group)).expect("read crate dir").flatten() {
            let krate = entry.path();
            if !krate.join("Cargo.toml").is_file() {
                continue;
            }
            crates += 1;
            let mut files = Vec::new();
            rust_sources(&krate.join("src"), &mut files);
            for f in files {
                let depth = f.parent().and_then(|p| p.strip_prefix(&krate).ok()).map_or(0, |p| p.components().count());
                let src = std::fs::read_to_string(&f).unwrap_or_default();
                hits.extend(includes_outside_crate(&src, depth).into_iter().map(|n| format!("{}:{n}", f.display())));
            }
        }
    }
    assert!(crates > 5, "found only {crates} crates");
    assert!(hits.is_empty(), "embed files from inside the crate so it packages for crates.io: {hits:?}");
}

#[test]
fn include_outside_crate_is_found() {
    let src = "let a = include_str!(\"../sql/x.sql\");\nlet b = include_bytes!(concat!(\"../../../sql/\", $f));\n";
    assert_eq!(includes_outside_crate(src, 1), vec![2]);
    assert_eq!(includes_outside_crate(src, 0), vec![1, 2]);
    assert_eq!(includes_outside_crate("include_str!(concat!(\"../migrations/\", $file))", 1), Vec::<usize>::new());
}

fn cells(line: &str) -> Option<Vec<&str>> {
    let inner = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

fn is_row_id(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_uppercase()) && s.len() > 1 && c.all(|d| d.is_ascii_digit())
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

/// Row ids, the machine ids they may name, and the heading anchors of a benchmarks file.
fn benchmark_rows(doc: &str) -> (Vec<String>, Vec<String>) {
    let mut machines = Vec::new();
    let mut ids = Vec::new();
    let mut header: Option<Vec<String>> = None;
    for line in doc.lines() {
        let Some(row) = cells(line) else {
            header = None;
            continue;
        };
        let Some(h) = &header else {
            header = Some(row.iter().map(std::string::ToString::to_string).collect());
            continue;
        };
        if row.iter().all(|c| c.chars().all(|ch| ch == '-')) {
            continue;
        }
        if h[0] == "Id" {
            machines.push(row[0].to_string());
            continue;
        }
        assert_eq!(h[0], "Row", "unknown table: {line}");
        assert!(is_row_id(row[0]), "row id {:?}: {line}", row[0]);
        assert_eq!(row.len(), h.len(), "cell count: {line}");
        let col = |name: &str| row[h.iter().position(|c| c == name).unwrap_or_else(|| panic!("no {name} column: {line}"))];
        for name in ["Measure", "Value", "Runs (range)", "Command"] {
            if h.iter().any(|c| c == name) {
                assert!(!col(name).is_empty(), "{} has no {name}", row[0]);
            }
        }
        assert!(is_date(col("Date")), "{} date {:?}", row[0], col("Date"));
        assert!(machines.iter().any(|m| m == col("Machine")), "{} machine {:?} isn't in Machines", row[0], col("Machine"));
        assert!(!ids.contains(&row[0].to_string()), "duplicate row {}", row[0]);
        ids.push(row[0].to_string());
    }
    let anchors = doc.lines().filter_map(|l| l.strip_prefix("## ")).map(slug).collect();
    (ids, anchors)
}

/// Every `docs/benchmarks.md` link: the anchor must exist, and so must each row id in its text.
fn check_readme_links(readme: &str, ids: &[String], anchors: &[String]) -> usize {
    let mut links = 0;
    for (at, _) in readme.match_indices("](docs/benchmarks.md") {
        let text = &readme[readme[..at].rfind('[').expect("link text") + 1..at];
        let rest = &readme[at + "](docs/benchmarks.md".len()..];
        let target = &rest[..rest.find(')').expect("link end")];
        if let Some(anchor) = target.strip_prefix('#') {
            assert!(anchors.iter().any(|a| a == anchor), "README links #{anchor}, which docs/benchmarks.md lacks");
        }
        for id in text.split([',', ' ']).filter(|t| is_row_id(t)) {
            assert!(ids.iter().any(|r| r == id), "README cites row {id}, which docs/benchmarks.md lacks");
        }
        links += 1;
    }
    links
}

#[test]
fn benchmarks_doc_rows_are_complete_and_readme_quotes_only_its_rows() {
    let (ids, anchors) = benchmark_rows(&repo_file("docs/benchmarks.md"));
    let readme = repo_file("README.md");
    assert!(check_readme_links(&readme, &ids, &anchors) > 0, "README links no benchmark row");
    // "~170 MB" is an estimate: published numbers are measured, and quoted from a row.
    assert!(!readme.contains('~'), "README has an approximate number; measure it into docs/benchmarks.md");
}

#[test]
#[should_panic(expected = "machine")]
fn benchmark_rows_need_a_known_machine() {
    benchmark_rows(
        "| Id | Machine |\n| --- | --- |\n| `a` | x |\n\n| Row | Measure | Value | Date | Machine | Command |\n| --- | --- | --- | --- | --- | --- |\n| B1 | m | 1 s | 2026-12-10 | `b` | c |\n",
    );
}

#[test]
#[should_panic(expected = "date")]
fn benchmark_rows_need_a_date() {
    benchmark_rows(
        "| Row | Measure | Value | Date | Machine | Command |\n| --- | --- | --- | --- | --- | --- |\n| B1 | m | 1 s | recently | `a` | c |\n",
    );
}

#[test]
#[should_panic(expected = "cites row B9")]
fn readme_cannot_cite_a_missing_row() {
    check_readme_links("fast ([B9](docs/benchmarks.md#build-loop))", &["B1".into()], &["build-loop".into()]);
}

#[test]
#[should_panic(expected = "#sizes")]
fn readme_cannot_link_a_missing_section() {
    check_readme_links("[S1](docs/benchmarks.md#sizes)", &["S1".into()], &["build-loop".into()]);
}

/// The name prefixes CI's `test` job skips on a pull request that changes none of the release
/// tests' inputs (`.github/workflows/ci.yml`, `release` in ci-verdict.toml).
const RELEASE_TEST_PREFIXES: &[&str] = &["changelog_", "first_publish_", "publish_", "release_", "set_version_"];

/// What a release-script test calls: the helpers that run a script under scripts/release.
const RELEASE_HARNESS: &[&str] = &["publish_sh(", "release_sh_with_fake_cargo(", "release_script(", "script("];

/// The `#[test]` functions of `source` whose name a prefix matches but whose body calls no
/// release-script helper (directly or through a setup helper that wraps one).
fn release_named_tests_without_harness(source: &str) -> Vec<String> {
    // A setup helper counts when its own body reaches the harness (checked one level deep).
    let mut bodies: Vec<(String, bool, String)> = Vec::new();
    let (mut name, mut is_test, mut body, mut test_attr) = (None::<String>, false, String::new(), false);
    for line in source.lines() {
        if line == "#[test]" || line.starts_with("#[tokio::test") {
            test_attr = true;
        }
        if let Some(rest) = line.strip_prefix("fn ").or_else(|| line.strip_prefix("async fn ")) {
            name = rest.split('(').next().map(str::to_string);
            is_test = test_attr;
            test_attr = false;
            body.clear();
        }
        if name.is_some() {
            body.push_str(line);
            body.push('\n');
        }
        if line == "}"
            && let Some(n) = name.take()
        {
            bodies.push((n, is_test, std::mem::take(&mut body)));
        }
    }
    let uses_harness = |text: &str| RELEASE_HARNESS.iter().any(|h| text.contains(h));
    let wrappers: Vec<&str> = bodies.iter().filter(|(_, t, b)| !t && uses_harness(b)).map(|(n, _, _)| n.as_str()).collect();
    bodies
        .iter()
        .filter(|(n, t, _)| *t && RELEASE_TEST_PREFIXES.iter().any(|p| n.starts_with(p)))
        .filter(|(_, _, b)| !uses_harness(b) && !wrappers.iter().any(|w| b.contains(&format!("{w}("))))
        .map(|(n, _, _)| n.clone())
        .collect()
}

#[test]
fn only_release_script_tests_take_a_name_the_pull_request_filter_skips() {
    let stray = release_named_tests_without_harness(include_str!("e2e.rs"));
    assert!(
        stray.is_empty(),
        "{stray:?} take a release-script test name (skipped on a PR that changes none of their inputs) but run no script under scripts/release: rename them"
    );
    let ci = repo_file(".github/workflows/ci.yml");
    let filter = format!("test(/^({})/)", RELEASE_TEST_PREFIXES.join("|"));
    assert!(ci.contains(&filter), "ci.yml's release-test filter no longer matches RELEASE_TEST_PREFIXES ({filter})");
}

#[test]
fn a_test_named_like_a_release_test_without_the_harness_is_found() {
    let source = "#[test]\nfn release_wire_format_is_stable() {\n    assert!(true);\n}\n#[test]\nfn publish_ok() {\n    publish_sh(a, b, c);\n}\n\
         #[tokio::test(flavor = \"multi_thread\")]\nasync fn release_drains_connections() {\n    assert!(true);\n}\n";
    assert_eq!(
        release_named_tests_without_harness(source),
        vec!["release_wire_format_is_stable".to_string(), "release_drains_connections".to_string()]
    );
}

// The release scripts (README "Releases"), run against throwaway repositories and workspaces with
// stand-ins for cargo, gh and release-plan: no network, and what release-plan decides is tested in
// its own repository.
// CI's `test` job skips the tests named `changelog_`, `first_publish_`, `publish_`, `release_` and
// `set_version_` on a pull request that changes none of their inputs (`release_tests` in
// ci-verdict.toml): a release-script test takes one of those names, and no other test does.
/// A fresh directory for one test, removed when it drops, on a failed assertion too (reseetz-testkit).
#[cfg(unix)]
fn scratch(name: &str) -> reseetz_testkit::Scratch {
    reseetz_testkit::Scratch::new(&format!("e2e-{name}"))
}

#[cfg(unix)]
fn write(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("path has a parent")).expect("create parent dir");
    std::fs::write(path, text).expect("write file");
}

#[cfg(unix)]
fn script(name: &str) -> std::path::PathBuf {
    repo_root().join("scripts/release").join(name)
}

#[cfg(unix)]
fn executable(path: &std::path::Path) {
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
}

/// A stand-in `release-plan` in `dir/bin`: records each call in `$FAKE_CALLS` and answers from
/// FAKE_* env vars (the scripts' changelog and publish commands). Returns `dir/bin`, first on PATH.
#[cfg(unix)]
fn fake_release_plan(dir: &std::path::Path) -> std::path::PathBuf {
    let bin = dir.join("bin");
    write(
        &bin.join("release-plan"),
        r#"#!/bin/sh
echo "$*" >> "$FAKE_CALLS"
case "$*" in
  "publish unpublished") printf '%s' "${FAKE_UNPUBLISHED:-}" ;;
  "publish list") printf '%s' "${FAKE_LIST:-}" ;;
  "changelog cut "*)
    if [ "${FAKE_CUT_RC:-0}" != 0 ]; then
      echo "release-plan: nothing under '## [Unreleased]' in CHANGELOG.md and no fragments in changelog.d/: add the user-visible changes first" >&2
      exit "$FAKE_CUT_RC"
    fi ;;
  "changelog section "*) printf '%s' "${FAKE_SECTION:-}" ;;
  *) echo "release-plan: unexpected $*" >&2; exit 2 ;;
esac
"#,
    );
    executable(&bin.join("release-plan"));
    bin
}

/// The env for a script under test with `fake_release_plan(dir)`: PATH with it first, its calls
/// file, and `vars`.
#[cfg(unix)]
fn fake_release_plan_env(dir: &std::path::Path, vars: &[(&str, &str)]) -> Vec<(String, String)> {
    let bin = fake_release_plan(dir);
    let _ = std::fs::remove_file(dir.join("plan-calls"));
    let mut env = vec![
        ("PATH".to_owned(), format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default())),
        ("FAKE_CALLS".to_owned(), dir.join("plan-calls").display().to_string()),
    ];
    env.extend(vars.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())));
    env
}

/// Runs the release script `name` with `args` in `ws`, with a cargo stand-in that records every
/// call except `metadata` and a release-plan stand-in (`vars` are its FAKE_* env).
/// Returns (success, stdout, recorded cargo calls).
#[cfg(unix)]
fn release_sh_with_fake_cargo(name: &str, ws: &std::path::Path, args: &[&str], vars: &[(&str, &str)]) -> (bool, String, String) {
    let calls = ws.join("calls");
    let _ = std::fs::remove_file(&calls);
    let fake = ws.join("fake-cargo");
    write(&fake, &format!("#!/bin/sh\nif [ \"$1\" = metadata ]; then exec cargo \"$@\"; fi\necho \"$*\" >> '{}'\n", calls.display()));
    executable(&fake);
    let env = fake_release_plan_env(ws, vars);
    let out = std::process::Command::new("bash")
        .arg(script(name))
        .args(args)
        .current_dir(ws)
        .env("CARGO", &fake)
        .env("GITHUB_REPOSITORY", "owner/repo")
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .expect("run a release script");
    let recorded = std::fs::read_to_string(&calls).unwrap_or_default();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), recorded)
}

/// A workspace of `ab`, `abc` and `beta` at 0.2.0, plus `gamma`, which keeps `publish = false`.
#[cfg(unix)]
fn publish_workspace(name: &str) -> reseetz_testkit::Scratch {
    let ws = scratch(name);
    write(&ws.join("Cargo.toml"), "[workspace]\nresolver = \"3\"\nmembers = [\"ab\", \"abc\", \"beta\", \"gamma\"]\n");
    for krate in ["ab", "abc", "beta", "gamma"] {
        let publish = if krate == "gamma" { "publish = false\n" } else { "" };
        write(
            &ws.join(krate).join("Cargo.toml"),
            &format!("[package]\nname = \"{krate}\"\nversion = \"0.2.0\"\nedition = \"2024\"\n{publish}"),
        );
        write(&ws.join(krate).join("src/lib.rs"), "");
    }
    ws
}

/// Runs preflight.sh at `level` in `ws`, with a gh stand-in that answers 404 for the environments
/// in `missing` and 200 for the rest, and a release-plan stand-in (`vars` are its FAKE_* env).
/// Returns (success, stdout).
#[cfg(unix)]
fn preflight_sh(ws: &std::path::Path, level: &str, missing: &[&str], vars: &[(&str, &str)]) -> (bool, String) {
    let bin = fake_release_plan(ws);
    let _ = std::fs::remove_file(ws.join("plan-calls"));
    let mut gh = String::from("#!/bin/sh\ncase \"$2\" in\n");
    for env in missing {
        gh.push_str(&format!("  */environments/{env}) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;\n"));
    }
    gh.push_str("esac\nexit 0\n");
    write(&bin.join("gh"), &gh);
    executable(&bin.join("gh"));
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let out = std::process::Command::new("bash")
        .arg(script("preflight.sh"))
        .arg(level)
        .current_dir(ws)
        .env("PATH", path)
        .env("GITHUB_REPOSITORY", "owner/repo")
        .env("FAKE_CALLS", ws.join("plan-calls"))
        .envs(vars.iter().map(|(k, v)| (*k, *v)))
        .output()
        .expect("run preflight.sh");
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned())
}

#[test]
#[cfg(unix)]
fn release_preflight_fails_on_unpublished_crates_and_warns_on_missing_environments() {
    let ws = publish_workspace("preflight");
    let list = "ab 0.2.0\nabc 0.2.0\nbeta 0.2.0\n";
    let unpublished = [("FAKE_LIST", list), ("FAKE_UNPUBLISHED", "beta\n")];

    let (ok, out) = preflight_sh(&ws, "error", &["crates-io"], &unpublished);
    assert!(!ok, "a release fails in its first job:\n{out}");
    assert!(out.contains("::error::crates never published: beta "), "{out}");
    assert!(out.contains("::warning::environment 'crates-io' is missing"), "a missing environment only warns: {out}");
    assert!(!out.contains("'release' is missing"), "{out}");
    let calls = std::fs::read_to_string(ws.join("plan-calls")).expect("read plan-calls");
    assert_eq!(calls, "publish list\npublish unpublished\n", "preflight asks release-plan for both lists");

    let (ok, out) = preflight_sh(&ws, "warning", &["crates-io"], &unpublished);
    assert!(ok, "a dry run only warns:\n{out}");
    assert!(out.contains("::warning::crates never published: beta "), "{out}");

    let on_index = [("FAKE_LIST", list), ("FAKE_UNPUBLISHED", "")];
    let (ok, out) = preflight_sh(&ws, "error", &[], &on_index);
    assert!(ok, "{out}");
    assert!(out.starts_with("release setup: ok (release crates-io;"), "{out}");

    let none_publishable = [("FAKE_LIST", ""), ("FAKE_UNPUBLISHED", "")];
    let (ok, out) = preflight_sh(&ws, "error", &[], &none_publishable);
    assert!(ok && out.starts_with("release setup: ok (release"), "no crates-io environment with nothing publishable: {out}");

    let (ok, out) = preflight_sh(&ws, "Error", &[], &none_publishable);
    assert!(!ok && out.is_empty(), "an unknown level is a usage error, not a silent pass: {out}");
}

#[test]
#[cfg(unix)]
fn first_publish_publishes_only_crates_the_index_has_never_seen() {
    let ws = publish_workspace("first-publish");
    // `ab` is up to date and `abc` has an older release: neither is new, so neither goes up with
    // the personal token (abc 0.2.0 waits for the release). `beta` was never published.
    let vars = [("FAKE_UNPUBLISHED", "beta\n"), ("FAKE_LIST", "ab 0.2.0\nabc 0.2.0\nbeta 0.2.0\n")];
    let (ok, out, calls) = release_sh_with_fake_cargo("first-publish.sh", &ws, &[], &vars);
    assert!(ok, "{out}");
    assert_eq!(calls, "publish --locked -p beta\n");
    let plan_calls = std::fs::read_to_string(ws.join("plan-calls")).expect("read plan-calls");
    assert_eq!(plan_calls, "publish unpublished\npublish list\n");
    assert!(out.contains("Never published (1): beta "), "{out}");
    assert!(out.contains("https://crates.io/crates/beta/settings/new-trusted-publisher"), "{out}");
    assert!(out.contains("Repository owner: owner   Repository name: repo"), "{out}");
}

#[test]
#[cfg(unix)]
fn set_version_rewrites_the_workspace_version_and_internal_pins() {
    let dir = scratch("set-version");
    write(&dir.join("Cargo.toml"), &repo_file("Cargo.toml"));
    let run = |v: &str| {
        std::process::Command::new("bash").arg(script("set-version.sh")).arg(v).current_dir(&dir).output().expect("run set-version.sh")
    };

    let out = run("1.2.3-rc.1");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let root = std::fs::read_to_string(dir.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(root.contains("[workspace.package]\nversion = \"1.2.3-rc.1\"\n"));
    let pins: Vec<&str> = root.lines().filter(|l| l.starts_with("reseetz-") && l.contains("path = ")).collect();
    assert!(pins.len() >= 5, "internal deps not found: {pins:?}");
    for pin in pins {
        assert!(pin.ends_with(", version = \"=1.2.3-rc.1\" }"), "pin not rewritten: {pin}");
    }

    assert_eq!(run("1.2").status.code(), Some(2), "a malformed version is refused");
}

// The release-PR flow (README "Releases"): release.sh and notes.sh,
// run against throwaway git repositories with a local bare origin and stand-ins for cargo, gh and
// release-plan.

/// Runs `git args` in `dir` with a fixed identity; panics on failure. Returns stdout.
#[cfg(unix)]
fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=reseetz-e2e",
            "-c",
            "user.email=reseetz-e2e@example.invalid",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("run git");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Runs a release script in `dir` with `env`; returns (exit code, stdout, stderr).
#[cfg(unix)]
fn release_script(dir: &std::path::Path, name: &str, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String, String) {
    let out = std::process::Command::new("bash")
        .arg(script(name))
        .args(args)
        .current_dir(dir)
        .envs(env.iter().copied())
        .env("GIT_AUTHOR_NAME", "reseetz-e2e")
        .env("GIT_AUTHOR_EMAIL", "reseetz-e2e@example.invalid")
        .env("GIT_COMMITTER_NAME", "reseetz-e2e")
        .env("GIT_COMMITTER_EMAIL", "reseetz-e2e@example.invalid")
        .output()
        .unwrap_or_else(|e| panic!("run {name}: {e}"));
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[cfg(unix)]
const CHANGELOG: &str = "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- the thing\n\n## [0.1.0] - 2026-01-01\n\n- first\n";

/// A repository holding this checkout's Cargo.toml plus `changelog`, with
/// one commit on `main`.
#[cfg(unix)]
fn release_repo(name: &str, changelog: &str) -> reseetz_testkit::Scratch {
    let dir = scratch(name);
    write(&dir.join("Cargo.toml"), &repo_file("Cargo.toml"));
    write(&dir.join("CHANGELOG.md"), changelog);
    git(&dir, &["init", "-q"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "init"]);
    dir
}

/// AGENTS.md is read on every agent turn, so its size is a cost on every turn: it keeps its
/// sections in order and within a byte budget (issue #36). Grow the rules by moving detail into
/// docs/, not by raising the budget.
#[test]
fn agents_md_keeps_its_sections_and_size_budget() {
    let agents = repo_file("AGENTS.md");
    let sections: Vec<&str> = agents.lines().filter_map(|l| l.strip_prefix("## ")).collect();
    assert_eq!(
        sections,
        [
            "Purpose",
            "Properties that must never break",
            "Next",
            "Working rules",
            "Layout",
            "Benchmarks and public docs",
            "CI",
            "Build & validate",
            "Unsafe boundaries",
            "Map"
        ],
        "AGENTS.md sections changed: update this list and docs/development.md together"
    );
    let map = agents.find("\n## Map\n").expect("a Map section");
    let (rules, map) = agents.split_at(map);
    // Measured with the template's names: a renamed copy's longer prefix (reseetz_core -> acme_core) isn't
    // growth, and the budget would otherwise depend on the name chosen in init.py.
    let (rules_len, map_len) = (len_as_template(rules), len_as_template(map));
    assert!(rules_len <= 11_500, "AGENTS.md rules are {rules_len} bytes (as the template), over the 11,500 budget");
    assert!(map_len <= 3_000, "AGENTS.md Map is {map_len} bytes (as the template), over the 3,000 budget: one line per crate");
    assert!(!agents.contains("Push directly to `main`"), "branch and PR, never push to main");
}

/// `text`'s length in bytes with the names init.py gave this copy (`.template.toml`'s `name` and
/// `bin`) counted as the template's `reseetz`; the plain length in the template itself.
fn len_as_template(text: &str) -> usize {
    let Ok(origin) = std::fs::read_to_string(repo_root().join(".template.toml")) else { return text.len() };
    let field = |key: &str| {
        origin.lines().find_map(|l| l.strip_prefix(&format!("{key} = \"")).and_then(|v| v.strip_suffix('"')).map(str::to_owned))
    };
    let (Some(name), Some(bin)) = (field("name"), field("bin")) else { return text.len() };
    let upper = name.to_uppercase();
    let prefixes = [format!("{name}-"), format!("{name}_"), format!("{upper}_")];
    let extra = |word: &str| word.len().saturating_sub(2);
    let growth: usize = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|token| {
            if token == bin {
                extra(&bin)
            } else if prefixes.iter().any(|p| token.starts_with(p.as_str())) {
                extra(&name)
            } else {
                0
            }
        })
        .sum();
    text.len().saturating_sub(growth)
}

/// The rows of the README table under `heading`: each row's first cell.
fn readme_table_keys(heading: &str) -> Vec<String> {
    let readme = repo_file("README.md");
    let at = readme.find(&format!("\n{heading}\n")).unwrap_or_else(|| panic!("README has no {heading}"));
    let body = &readme[at + heading.len() + 2..];
    let body = &body[..body.find("\n#").unwrap_or(body.len())];
    body.lines()
        .filter(|l| l.starts_with("| `"))
        .map(|l| l.trim_start_matches("| ").split(" |").next().unwrap_or_default().to_owned())
        .collect()
}

/// README "Commands" names every `reseetz` subcommand and no other: a hand-kept table that mirrors the
/// code drifts unless something checks it (AGENTS.md, "Layout").
#[test]
fn readme_command_table_matches_the_cli() {
    let help = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).arg("--help").output().expect("reseetz --help");
    let help = String::from_utf8_lossy(&help.stdout);
    let commands = help.split("Commands:\n").nth(1).expect("reseetz --help lists commands");
    let mut cli: Vec<&str> =
        commands.lines().take_while(|l| l.starts_with("  ")).filter_map(|l| l.split_whitespace().next()).filter(|c| *c != "help").collect();
    let mut readme: Vec<String> = readme_table_keys("## Commands")
        .iter()
        .flat_map(|cell| {
            cell.split("`reseetz ").skip(1).map(|c| c.split([' ', '`']).next().unwrap_or_default().to_owned()).collect::<Vec<_>>()
        })
        .collect();
    cli.sort_unstable();
    readme.sort();
    assert_eq!(readme, cli, "README \"## Commands\" and `reseetz --help` list different subcommands");
}

/// apps/reseetz/Cargo.toml's `cargo binstall` templates name the archive package-cli.sh builds and the
/// binary inside it; a template that drifts from the archive layout fails the check.
#[test]
#[cfg(unix)]
fn binstall_metadata_names_the_packaged_archive() {
    let dir = scratch("binstall");
    let target = "x86_64-unknown-linux-gnu";
    write(&dir.join(format!("target/{target}/dist/reseetz")), "rb");
    write(&dir.join("README.md"), "readme");
    write(&dir.join("LICENSE-FSL.md"), "license");
    let (code, _, err) = release_script(&dir, "package-cli.sh", &["0.2.0", target], &[]);
    assert_eq!(code, Some(0), "{err}");

    let manifest = repo_root().join("apps/reseetz/Cargo.toml");
    let manifest = manifest.to_str().expect("utf-8 path");
    let env = [("MANIFEST", manifest), ("TARGETS", target)];
    let (code, out, err) = release_script(&dir, "check-binstall.sh", &["dist", "0.2.0"], &env);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains(&format!("reseetz-0.2.0-{target}.tar.gz → reseetz-0.2.0-{target}/reseetz")), "{out}");

    // A `v` in the archive's directory (the tag has one, the archive doesn't) is caught.
    let drifted = dir.join("drifted.toml");
    write(&drifted, &repo_file("apps/reseetz/Cargo.toml").replace("bin-dir = \"reseetz-", "bin-dir = \"reseetz-v"));
    let env = [("MANIFEST", drifted.to_str().expect("utf-8 path")), ("TARGETS", target)];
    let (code, _, err) = release_script(&dir, "check-binstall.sh", &["dist", "0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains(&format!("bin-dir reseetz-v0.2.0-{target}/reseetz is not in")), "{err}");

    // A target with no archive in dist is caught too.
    let env = [("MANIFEST", manifest), ("TARGETS", "aarch64-apple-darwin")];
    let (code, _, err) = release_script(&dir, "check-binstall.sh", &["dist", "0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("reseetz-0.2.0-aarch64-apple-darwin.tar.gz, which is not in dist"), "{err}");
}

/// The license is chosen once, in root Cargo.toml (`scripts/template/init.py --license` switches
/// it): every manifest that names one, the license files and every crate's links to them, the
/// README's License section, CONTRIBUTING, `deny.toml`'s allow list and the release metadata
/// (`license.sh`) must all say the same.
#[test]
#[cfg(unix)]
fn license_is_one_choice_everywhere() {
    let root = repo_root();
    let manifest_license =
        |text: &str| text.lines().find_map(|l| l.strip_prefix("license = \"").and_then(|l| l.strip_suffix('"')).map(str::to_owned));
    let spdx = manifest_license(&repo_file("Cargo.toml")).expect("root Cargo.toml sets license");
    let files: Vec<&str> = match spdx.as_str() {
        "MIT OR Apache-2.0" => vec!["LICENSE-MIT", "LICENSE-APACHE"],
        "MIT" => vec!["LICENSE-MIT"],
        "Apache-2.0" => vec!["LICENSE-APACHE"],
        "FSL-1.1-ALv2" => vec!["LICENSE-FSL.md"],
        other => panic!("license {other:?}: this test knows MIT, Apache-2.0, MIT OR Apache-2.0 and FSL-1.1-ALv2"),
    };

    // mek's machines test an archive of the commit, with no `.git`: there, every file outside `target`.
    let tracked = if root.join(".git").exists() {
        git(&root, &["ls-files"])
    } else {
        let find = std::process::Command::new("find")
            .args([".", "-name", "target", "-prune", "-o", "!", "-type", "d", "-print"])
            .current_dir(&root)
            .output()
            .expect("run find");
        assert!(find.status.success(), "find: {}", String::from_utf8_lossy(&find.stderr));
        String::from_utf8_lossy(&find.stdout).lines().map(|l| format!("{}\n", l.trim_start_matches("./"))).collect()
    };
    let mut crate_dirs = std::collections::BTreeMap::<&str, Vec<&str>>::new();
    for path in tracked.lines() {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        if name == "Cargo.toml" {
            if let Some(own) = manifest_license(&repo_file(path)) {
                assert_eq!(own, spdx, "{path}: license differs from root Cargo.toml's");
            }
        } else if name.starts_with("LICENSE") {
            assert!(files.contains(&name), "{path}: {spdx} has no {name}; init.py --license removes it");
            crate_dirs.entry(dir).or_default().push(name);
        }
    }
    for (dir, mut have) in crate_dirs {
        have.sort_unstable();
        let mut want = files.clone();
        want.sort_unstable();
        assert_eq!(have, want, "{dir:?}: license files");
    }

    let readme = repo_file("README.md");
    let section = readme.split("\n## License\n").nth(1).expect("README has a License section");
    let section = section.split("\n## ").next().unwrap_or(section);
    for name in ["LICENSE-MIT", "LICENSE-APACHE", "LICENSE-FSL.md"] {
        let linked = section.contains(&format!("]({name})"));
        assert_eq!(linked, files.contains(&name), "README's License section and {name} for {spdx}");
    }
    let contributing = repo_file("CONTRIBUTING.md").replace('\n', " ");
    assert!(contributing.contains(&format!("licensed under {spdx}, as in")), "CONTRIBUTING.md names {spdx}");
    let deny = repo_file("deny.toml");
    // FSL-1.1-ALv2 is never an allowed dependency license: reseetz's own crates are private to cargo-deny.
    let allowed = if spdx == "FSL-1.1-ALv2" { vec![] } else { spdx.split(" OR ").collect() };
    for id in allowed {
        assert!(deny.contains(&format!("\"{id}\",")), "deny.toml's license allow list lacks {id}");
    }

    let (code, out, err) = release_script(&root, "license.sh", &[], &[]);
    assert_eq!((code, out.trim()), (Some(0), spdx.as_str()), "{err}");
}

/// The section a stand-in release-plan prints for the release's version.
#[cfg(unix)]
const RELEASE_SECTION: &str = "### Added\n\n- a new API\n\n### Fixed\n\n- the thing\n";

/// A repo (`release_repo`) pushed to a local bare origin, and stand-ins for cargo and gh that
/// record their arguments (gh also keeps the PR body) in the origin's directory as `calls`, plus
/// a stand-in release-plan (`fake_release_plan_env`). Returns (repo, origin, env).
#[cfg(unix)]
fn release_pr_setup(name: &str, changelog: &str) -> (reseetz_testkit::Scratch, reseetz_testkit::Scratch, Vec<(String, String)>) {
    let dir = release_repo(name, changelog);
    let origin = scratch(&format!("{name}-origin"));
    git(&dir, &["init", "-q", "--bare", origin.to_str().expect("utf-8 path")]);
    git(&dir, &["remote", "add", "origin", origin.to_str().expect("utf-8 path")]);
    git(&dir, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let calls = origin.join("calls");
    let mut env = vec![("RELEASE_DATE".to_owned(), "2026-12-11".to_owned())];
    for (tool, body) in [
        ("cargo", format!("#!/bin/sh\necho \"cargo $*\" >> '{0}'\n", calls.display())),
        (
            "gh",
            format!(
                "#!/bin/sh\necho \"gh $*\" >> '{0}'\nwhile [ $# -gt 0 ]; do [ \"$1\" = --body-file ] && cat \"$2\" >> '{0}'; shift; done\n",
                calls.display()
            ),
        ),
    ] {
        let fake = origin.join(tool);
        write(&fake, &body);
        executable(&fake);
        env.push((tool.to_uppercase(), fake.display().to_string()));
    }
    env.extend(fake_release_plan_env(&origin, &[("FAKE_SECTION", RELEASE_SECTION)]));
    (dir, origin, env)
}

#[test]
#[cfg(unix)]
fn release_opens_a_pr_from_a_release_branch_and_never_tags() {
    let (dir, origin, env) = release_pr_setup("release-pr", CHANGELOG);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    write(&dir.join("changelog.d/api.added.md"), "- a new API\n");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "a change with a fragment"]);
    git(&dir, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(0), "{err}");

    // The branch is on origin with the version and the pins; release-plan cut the changelog; no
    // tag anywhere.
    let branch = git(&origin, &["rev-parse", "refs/heads/release/v0.2.0"]);
    assert_eq!(git(&origin, &["log", "-1", "--format=%s", &branch]), "Release v0.2.0");
    let toml = git(&origin, &["show", &format!("{branch}:Cargo.toml")]);
    assert!(toml.contains("[workspace.package]\nversion = \"0.2.0\"\n") && toml.contains("version = \"=0.2.0\""));
    assert_eq!(git(&origin, &["tag", "-l"]), "", "the release workflow makes the tag, not release.sh");
    assert_eq!(git(&dir, &["tag", "-l"]), "");

    let plan_calls = std::fs::read_to_string(origin.join("plan-calls")).expect("read plan-calls");
    assert_eq!(plan_calls, "changelog cut 0.2.0 2026-12-11\nchangelog section 0.2.0\n");
    let calls = std::fs::read_to_string(origin.join("calls")).expect("read calls");
    assert!(calls.contains("cargo update --workspace --offline\n"), "{calls}");
    assert!(
        calls.contains("gh pr create --base main --head release/v0.2.0 --title Release v0.2.0 --body-file ")
            && calls.ends_with(&format!(
                "{RELEASE_SECTION}\n---\n\nMerge once the Release workflow's dry run on this PR passes: merging publishes v0.2.0.\n"
            )),
        "the PR body is the changelog section and when to merge: {calls}"
    );

    // Again: the branch is already on origin.
    git(&dir, &["switch", "-q", "--detach", "origin/main"]);
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("already on origin"), "{err}");
}

#[test]
#[cfg(unix)]
fn release_refuses_a_dirty_tree_an_existing_tag_or_an_empty_changelog() {
    let (dir, _origin, env) = release_pr_setup("release-refuse", CHANGELOG);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let pushed = |dir: &std::path::Path| git(dir, &["ls-remote", "--heads", "origin", "release/*"]);

    write(&dir.join("stray"), "x");
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("not clean"), "{err}");
    std::fs::remove_file(dir.join("stray")).expect("remove stray");

    // The tag only on origin (made by an earlier release) still counts.
    git(&dir, &["tag", "v0.2.0"]);
    git(&dir, &["push", "-q", "origin", "v0.2.0"]);
    git(&dir, &["tag", "-d", "v0.2.0"]);
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("v0.2.0 exists"), "{err}");

    let (code, _, _) = release_script(&dir, "release.sh", &["0.2"], &env);
    assert_eq!(code, Some(2), "a malformed version is refused");
    assert_eq!(pushed(&dir), "");

    let (dir, _origin, env) = release_pr_setup("release-empty", "# Changelog\n\n## [Unreleased]\n\n## [0.1.0] - 2026-01-01\n\n- first\n");
    let mut env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    env.push(("FAKE_CUT_RC", "1"));
    let (code, _, err) = release_script(&dir, "release.sh", &["0.2.0"], &env);
    assert_eq!(code, Some(1));
    assert!(err.contains("nothing under"), "{err}");
    assert_eq!(pushed(&dir), "", "nothing is pushed for an empty release");
}

#[test]
#[cfg(unix)]
fn notes_cover_an_untagged_commit() {
    // The release job writes notes before the tag exists, from the commit.
    let dir = release_repo("notes", CHANGELOG);
    git(&dir, &["tag", "v0.1.0"]);
    write(&dir.join("CHANGELOG.md"), &CHANGELOG.replace("## [Unreleased]\n", "## [Unreleased]\n\n## [0.2.0] - 2026-12-11\n"));
    git(&dir, &["commit", "-qam", "fix the thing"]);
    let head = git(&dir, &["rev-parse", "HEAD"]);
    let env = fake_release_plan_env(&dir, &[("FAKE_SECTION", "### Fixed\n\n- the thing\n"), ("GITHUB_REPOSITORY", "o/r")]);
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (code, out, err) = release_script(&dir, "notes.sh", &["v0.2.0", &head], &env);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.starts_with("### Fixed\n\n- the thing\n\n## Changes since v0.1.0\n\n- fix the thing ("), "{out}");
    assert!(out.contains("https://github.com/o/r/releases/download/v0.2.0/"));
    let plan_calls = std::fs::read_to_string(dir.join("plan-calls")).expect("read plan-calls");
    assert_eq!(plan_calls, "changelog section 0.2.0\n");
}

/// `scripts/leak-check.sh <cmd>` with its own temp dir, so the entries these checks plant never
/// reach the real one and other tests' scratch dirs never count.
#[cfg(target_os = "linux")]
fn leak_check(tmp: &std::path::Path, script: &str) -> (Option<i32>, String) {
    leak_check_in(tmp, tmp, script)
}

/// `leak_check` with `dirs` as the directory it searches and `tmp` as the command's `TMPDIR`.
#[cfg(target_os = "linux")]
fn leak_check_in(tmp: &std::path::Path, dirs: &std::path::Path, script: &str) -> (Option<i32>, String) {
    let out = std::process::Command::new(repo_root().join("scripts/leak-check.sh"))
        .args(["sh", "-c", script])
        .env("TMPDIR", tmp)
        .env("LEAK_CHECK_DIRS", dirs)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run leak-check.sh");
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
#[cfg(target_os = "linux")]
fn leak_check_fails_a_run_that_leaves_a_dir_or_a_process() {
    let tmp = scratch("leak-check");
    let (code, err) = leak_check(&tmp, "mkdir \"$TMPDIR/reseetz-test-made-and-removed\"; rmdir \"$TMPDIR/reseetz-test-made-and-removed\"");
    assert_eq!(code, Some(0), "{err}");

    let (code, err) = leak_check(&tmp, "exit 7");
    assert_eq!(code, Some(7), "the command's own failure wins: {err}");

    let (code, err) = leak_check(&tmp, "mkdir \"$TMPDIR/reseetz-test-left-behind\" \"$TMPDIR/other\"");
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("reseetz-test-left-behind") && !err.contains("other"), "only `reseetz-test-` entries count: {err}");

    // A directory given as a symlink is searched too: macOS's /tmp is one (-> private/tmp).
    let real = tmp.join("real");
    let link = tmp.join("link");
    std::fs::create_dir(&real).expect("mkdir real");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");
    let (code, err) = leak_check_in(&real, &link, "mkdir \"$TMPDIR/reseetz-test-behind-a-link\"");
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("reseetz-test-behind-a-link"), "{err}");

    // The bug behind #69: a shell stopped by pid orphans its child, which let go of the output,
    // so nextest's leak-timeout can't see it. The sweep lists the child and kills it. The child is a
    // subshell blocked on a fifo nobody writes, not a `sleep`: a process in the middle of an exec has
    // no arguments yet, so `ps` can list it as `[sleep]`. This one never execs.
    let (code, err) = leak_check(&tmp, "mkfifo \"$TMPDIR/never-written\"; (read -r _ <\"$TMPDIR/never-written\") >/dev/null 2>&1 & exit 0");
    assert_eq!(code, Some(3), "{err}");
    assert!(err.contains("never-written"), "{err}");
}

/// `reseetz key new` writes an owner-only key and prints only its public half; a second run
/// refuses; `key show` refuses a key that group or others can read.
#[cfg(unix)]
#[test]
fn key_new_refuses_to_overwrite_and_show_refuses_an_open_key() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = reseetz_testkit::Scratch::new("e2e-key");
    let file = dir.join("key.pk8");
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
            .args(args)
            .arg("--file")
            .arg(&file)
            .env_remove("RESEETZ_KEY_FILE")
            .output()
            .expect("reseetz key")
    };
    let made = run(&["key", "new"]);
    assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
    let public = String::from_utf8_lossy(&made.stdout).trim().to_owned();
    assert_eq!(public.len(), 64, "{public}");
    assert_eq!(std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
    let private = std::fs::read(&file).expect("read");
    let private_hex = private.iter().map(|b| format!("{b:02x}")).collect::<String>();
    assert!(!String::from_utf8_lossy(&made.stdout).contains(&private_hex));
    assert!(!String::from_utf8_lossy(&made.stderr).contains(&private_hex));

    let again = run(&["key", "new"]);
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("already exists"));
    assert_eq!(std::fs::read(&file).expect("read"), private, "the key is untouched");

    let shown = run(&["key", "show"]);
    assert_eq!(String::from_utf8_lossy(&shown.stdout).trim(), public);

    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let open = run(&["key", "show"]);
    assert!(!open.status.success());
    assert!(String::from_utf8_lossy(&open.stderr).contains("accessible to others"));
    assert_eq!(open.stdout, b"");
}

// `reseetz proxy` (#5): the built binary, pointed at a fake provider on loopback.

/// What the fake provider got: each request's `x-api-key`, path and body.
#[cfg(unix)]
type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, String, Vec<u8>)>>>;

/// The answer the fake provider gives every request.
#[cfg(unix)]
const FAKE_MESSAGE: &str =
    r#"{"id":"msg_01","type":"message","role":"assistant","content":[{"type":"text","text":"Hi."}],"stop_reason":"end_turn"}"#;

/// A stand-in Messages API on `http://127.0.0.1:<port>`, on its own runtime, so the tests that drive
/// the binary stay plain blocking code. Stops when dropped.
#[cfg(unix)]
struct FakeProvider {
    url: String,
    seen: Seen,
    _stop: oneshot::Sender<()>,
    _rt: tokio::runtime::Runtime,
}

#[cfg(unix)]
impl FakeProvider {
    fn start() -> FakeProvider {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
        let seen = Seen::default();
        let record = seen.clone();
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let record = record.clone();
            async move {
                let key = req.headers().get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                let path = req.uri().path().to_owned();
                let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.expect("request body");
                record.lock().expect("seen").push((key, path, body.to_vec()));
                (
                    [(http::header::CONTENT_TYPE, "application/json"), (http::HeaderName::from_static("request-id"), "req_fake")],
                    FAKE_MESSAGE,
                )
            }
        });
        let listener = rt.block_on(TcpListener::bind("127.0.0.1:0")).expect("bind");
        let url = format!("http://{}", listener.local_addr().expect("addr"));
        let (stop, rx) = oneshot::channel::<()>();
        rt.spawn(reseetz_server::serve(listener, app, ServeOptions::default(), async {
            let _ = rx.await;
        }));
        FakeProvider { url, seen, _stop: stop, _rt: rt }
    }
}

/// `reseetz proxy` with `args`, reading nothing from the host: `HOME` is `home` and no `RESEETZ_*`
/// or XDG variable is inherited.
#[cfg(unix)]
fn proxy_command(home: &std::path::Path, args: &[&std::ffi::OsStr]) -> std::process::Command {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"));
    cmd.arg("proxy").args(args).args(["--log-format", "json"]).env("HOME", home);
    for var in [
        "RESEETZ_LISTEN",
        "RESEETZ_UPSTREAM",
        "RESEETZ_KEY_FILE",
        "RESEETZ_RECEIPT_DIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "RUST_LOG",
        OTLP_VAR,
    ] {
        cmd.env_remove(var);
    }
    cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    cmd
}

/// Makes a signing key with `reseetz key new` in `dir/keys` and returns its path.
#[cfg(unix)]
fn proxy_key(dir: &std::path::Path) -> std::path::PathBuf {
    let file = dir.join("keys").join("key.pk8");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"))
        .args(["key", "new", "--file"])
        .arg(&file)
        .env_remove("RESEETZ_KEY_FILE")
        .output()
        .expect("reseetz key new");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    file
}

/// Waits for `child` to exit, for at most a generous cap (it is killed past it), and returns its
/// output. A proxy that should have refused but started instead fails here rather than hanging.
#[cfg(unix)]
fn wait_capped(child: reseetz_testkit::GroupChild, what: &str) -> std::process::Output {
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = rx.recv_timeout(Duration::from_secs(60));
    if out.is_err() {
        let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
    }
    waiter.join().expect("waiter");
    out.unwrap_or_else(|_| panic!("{what}: still running after 60 s")).expect("wait")
}

/// Runs `reseetz proxy` expecting it to refuse at startup: its exit code and stderr.
#[cfg(unix)]
fn proxy_refusal(home: &std::path::Path, args: &[&std::ffi::OsStr]) -> (Option<i32>, String) {
    let child = reseetz_testkit::spawn_group(&mut proxy_command(home, args)).expect("spawn reseetz proxy");
    let out = wait_capped(child, "a proxy that should refuse");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!stderr.contains("proxy listening"), "it refused before listening: {stderr}");
    (out.status.code(), stderr)
}

/// Sends one `POST /v1/messages` to `addr` over HTTP/1.1 and returns the raw response.
#[cfg(unix)]
fn agent_request(addr: SocketAddr, api_key: &str, body: &str) -> String {
    use std::io::{Read as _, Write as _};
    let mut tcp = std::net::TcpStream::connect(addr).expect("connect to the proxy");
    tcp.set_read_timeout(Some(Duration::from_secs(60))).expect("read timeout");
    let head = format!(
        "POST /v1/messages HTTP/1.1\r\nhost: {addr}\r\nx-api-key: {api_key}\r\nanthropic-version: 2023-06-01\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    tcp.write_all(head.as_bytes()).and_then(|()| tcp.write_all(body.as_bytes())).expect("send");
    let mut resp = String::new();
    tcp.read_to_string(&mut resp).expect("read the response");
    resp
}

/// A `reseetz proxy` that is listening, and what it has logged so far.
#[cfg(unix)]
struct RunningProxy {
    child: reseetz_testkit::GroupChild,
    addr: SocketAddr,
    lines: std::sync::mpsc::Receiver<String>,
    reader: std::thread::JoinHandle<()>,
    log: Vec<String>,
}

#[cfg(unix)]
impl RunningProxy {
    /// Starts the proxy on a free loopback port and waits for its "listening" line, the last in `log`.
    fn start(home: &std::path::Path, upstream: &str, key: &std::path::Path, receipts: &std::path::Path) -> RunningProxy {
        use std::io::BufRead as _;
        let mut child = reseetz_testkit::spawn_group(&mut proxy_command(
            home,
            &[
                "--listen".as_ref(),
                "127.0.0.1:0".as_ref(),
                "--upstream".as_ref(),
                upstream.as_ref(),
                "--key-file".as_ref(),
                key.as_ref(),
                "--receipt-dir".as_ref(),
                receipts.as_ref(),
            ],
        ))
        .expect("spawn reseetz proxy");

        // Every stderr line goes to the channel; the test waits on the "listening" line for the port.
        let stderr = child.child().stderr.take().expect("stderr");
        let (tx, lines) = std::sync::mpsc::channel::<String>();
        let reader = std::thread::spawn(move || {
            for line in std::io::BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let mut log = Vec::new();
        let addr: SocketAddr = loop {
            let line = lines.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|e| panic!("no listening line ({e}): {log:#?}"));
            log.push(line.clone());
            let v: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("stderr line isn't JSON ({e}): {line}"));
            if v["message"].as_str().is_some_and(|m| m.starts_with("proxy listening")) {
                break v["addr"].as_str().expect("addr field").parse().expect("socket address");
            }
        };
        RunningProxy { child, addr, lines, reader, log }
    }
}

/// The proxy starts on a free loopback port, forwards an agent's request to the provider and its
/// answer back unchanged, sets up the receipt directory owner-only, and stops cleanly on SIGTERM.
#[cfg(unix)]
#[test]
fn proxy_forwards_an_agent_request_and_stops_cleanly_on_sigterm() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("proxy-run");
    let key = proxy_key(&dir);
    let receipts = dir.join("data").join("receipts");
    let provider = FakeProvider::start();
    let RunningProxy { child, addr, lines, reader, mut log } = RunningProxy::start(&dir, &provider.url, &key, &receipts);
    assert!(addr.ip().is_loopback() && addr.port() != 0, "{addr}");
    assert_eq!(std::fs::metadata(&receipts).expect("receipt dir").permissions().mode() & 0o777, 0o700);

    let body = r#"{"model":"claude-sonnet-4-5","max_tokens":64,"messages":[{"role":"user","content":"Say hi."}]}"#;
    let api_key = "sk-ant-api03-e2e-not-real";
    let resp = agent_request(addr, api_key, body);
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert!(resp.to_ascii_lowercase().contains("request-id: req_fake"), "{resp}");
    assert!(resp.ends_with(FAKE_MESSAGE), "the provider's body arrives unchanged: {resp}");
    let seen = provider.seen.lock().expect("seen").clone();
    assert_eq!(seen, [(api_key.to_owned(), "/v1/messages".to_owned(), body.as_bytes().to_vec())]);

    let pid = child.id().to_string();
    let killed = std::process::Command::new("kill").args(["-TERM", &pid]).status().expect("kill -TERM");
    assert!(killed.success());
    let out = wait_capped(child, "the proxy after SIGTERM");
    reader.join().expect("reader");
    log.extend(lines.try_iter());
    assert!(out.status.success(), "a SIGTERM stops the proxy with exit 0: {:?}\n{log:#?}", out.status);
    assert!(log.iter().any(|l| l.contains("proxy stopped")), "{log:#?}");
    let receipt = receipts.join("00000000000000000000.receipt");
    let verified = verify_command(&[receipt.as_ref()]);
    assert!(verified.status.success(), "the exchange left a receipt that verifies: {}", verify_output_text(&verified));
    let all = log.join("\n");
    assert!(!all.contains(api_key), "the API key is never logged");
    let private = std::fs::read(&key).expect("key");
    assert!(!all.contains(&private.iter().map(|b| format!("{b:02x}")).collect::<String>()), "the private key is never logged");
}

/// A proxy started on a directory whose newest receipt is torn says so in its start-up line, and
/// `verify --chain` on the directory it leaves reports the same file and sequence, and the gap.
#[cfg(unix)]
#[test]
fn a_torn_receipt_shows_in_the_proxy_start_up_line_and_in_verify_chain() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("proxy-torn");
    let key = proxy_key(&dir);
    let receipts = dir.join("receipts");
    std::fs::create_dir(&receipts).expect("receipt dir");
    std::fs::set_permissions(&receipts, std::fs::Permissions::from_mode(0o700)).expect("owner-only");
    let provider = FakeProvider::start();
    let body = r#"{"model":"claude-sonnet-4-5","max_tokens":64,"messages":[{"role":"user","content":"Say hi."}]}"#;
    let run = |requests: usize| {
        let proxy = RunningProxy::start(&dir, &provider.url, &key, &receipts);
        for _ in 0..requests {
            let resp = agent_request(proxy.addr, "sk-ant-api03-e2e-not-real", body);
            assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
        }
        let killed = std::process::Command::new("kill").args(["-TERM", &proxy.child.id().to_string()]).status().expect("kill -TERM");
        assert!(killed.success());
        let out = wait_capped(proxy.child, "the proxy after SIGTERM");
        proxy.reader.join().expect("reader");
        assert!(out.status.success(), "{:?}", out.status);
        serde_json::from_str::<Value>(proxy.log.last().expect("the listening line")).expect("JSON")
    };

    let clean = run(2);
    assert_eq!(clean["skipped_receipts"], 0, "{clean}");
    assert!(!clean["message"].as_str().expect("message").contains("skipped"), "{clean}");

    let torn = receipts.join("00000000000000000001.receipt");
    let whole = std::fs::read(&torn).expect("the newest receipt");
    std::fs::write(&torn, &whole[..whole.len() / 2]).expect("tear it");
    let restarted = run(1);
    assert_eq!(restarted["skipped_receipts"], 1, "{restarted}");
    assert!(restarted["message"].as_str().expect("message").contains("do not verify (seq 1)"), "{restarted}");

    let out = verify_command(&["--chain".as_ref(), receipts.as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "a torn receipt must fail: {text}");
    for want in ["chain: 2 receipts", &format!("skipped seq 1: {}: ", torn.display()), "missing seq 1", "1 receipt file(s) do not verify"] {
        assert!(text.contains(want), "{want:?} missing from:\n{text}");
    }
    assert!(!text.contains("broken prev link"), "the links around the torn receipt hold: {text}");
}

/// Each bad setting is refused before the proxy listens, with a message that names it: exit 2 for a
/// usage error (clap's), 1 for a setting that fails its check.
#[cfg(unix)]
#[test]
fn proxy_refuses_bad_settings_before_it_listens() {
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt as _;
    let dir = scratch("proxy-refuse");
    let key = proxy_key(&dir);
    let receipts = dir.join("receipts");
    let provider = FakeProvider::start();
    let args = |listen: &str, upstream: &str, key: &std::path::Path, receipts: &std::path::Path| -> Vec<std::ffi::OsString> {
        [
            "--listen".as_ref(),
            OsStr::new(listen),
            "--upstream".as_ref(),
            OsStr::new(upstream),
            "--key-file".as_ref(),
            key.as_os_str(),
            "--receipt-dir".as_ref(),
            receipts.as_os_str(),
        ]
        .iter()
        .map(|s| s.to_os_string())
        .collect()
    };
    let refuse = |a: Vec<std::ffi::OsString>| proxy_refusal(&dir, &a.iter().map(std::ffi::OsString::as_os_str).collect::<Vec<_>>());

    // A missing key, with a hint to make one.
    let missing = dir.join("keys").join("missing.pk8");
    let (code, err) = refuse(args("127.0.0.1:0", &provider.url, &missing, &receipts));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("missing.pk8") && err.contains("reseetz key new"), "{err}");

    // A key others can read.
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let (code, err) = refuse(args("127.0.0.1:0", &provider.url, &key, &receipts));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("accessible to others"), "{err}");
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod");

    // An upstream `Upstream::new` refuses: plain http off loopback, and not a URL at all.
    for bad in ["http://example.com", "not a url"] {
        let (code, err) = refuse(args("127.0.0.1:0", bad, &key, &receipts));
        assert_eq!(code, Some(1), "{bad}: {err}");
        assert!(err.contains("--upstream"), "{bad}: {err}");
    }

    // A non-loopback listen address, refused by name.
    for bad in ["0.0.0.0:0", "[::]:0", "10.0.0.5:8080"] {
        let (code, err) = refuse(args(bad, &provider.url, &key, &receipts));
        assert_eq!(code, Some(2), "{bad}: {err}");
        assert!(err.contains("not a loopback address") && err.contains("loopback only"), "{bad}: {err}");
    }

    // A receipt directory others can enter, left as it was.
    let open = dir.join("open-receipts");
    std::fs::create_dir(&open).expect("mkdir");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let (code, err) = refuse(args("127.0.0.1:0", &provider.url, &key, &open));
    assert_eq!(code, Some(1), "{err}");
    assert!(err.contains("open-receipts") && err.contains("mode 755"), "{err}");
    assert_eq!(std::fs::metadata(&open).expect("meta").permissions().mode() & 0o777, 0o755);
    assert!(provider.seen.lock().expect("seen").is_empty(), "nothing was forwarded");
}

/// The standard variable for an OpenTelemetry collector, which `--otlp-endpoint` read too.
#[cfg(unix)]
const OTLP_VAR: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// `--otlp-endpoint` is gone: every command refuses it by name, as a usage error, instead of ignoring it.
#[test]
fn the_removed_otlp_flag_is_refused_by_every_command() {
    for command in [&["proxy"][..], &["key", "show"], &["verify", "x.receipt"]] {
        let mut args = vec!["--otlp-endpoint", "http://127.0.0.1:4318"];
        args.extend(command);
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).args(&args).output().expect("reseetz");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.contains("unexpected argument '--otlp-endpoint'"), "{args:?}: {err}");
    }
}

/// With the collector's variable set, the proxy warns that it exports no traces, before anything else it
/// logs. An empty value is unset. A one-shot command prints the same with the variable as without it.
#[cfg(unix)]
#[test]
fn an_otlp_endpoint_in_the_environment_is_warned_about_by_the_proxy_only() {
    let dir = scratch("otlp-variable");
    let missing = dir.join("no-key");
    // The proxy stops at its missing key, so what it logs is all there is.
    let proxy_log = |value: &str| {
        let child = reseetz_testkit::spawn_group(
            proxy_command(&dir, &["--listen".as_ref(), "127.0.0.1:0".as_ref(), "--key-file".as_ref(), missing.as_ref()])
                .env(OTLP_VAR, value),
        )
        .expect("spawn reseetz proxy");
        String::from_utf8(wait_capped(child, "a proxy without a key").stderr).expect("UTF-8")
    };
    let err = proxy_log("http://127.0.0.1:4318");
    let first: Value = serde_json::from_str(err.lines().next().expect("a line")).unwrap_or_else(|e| panic!("{e}: {err}"));
    assert_eq!(first["level"], "WARN", "{err}");
    assert!(first["message"].as_str().is_some_and(|m| m.contains(OTLP_VAR) && m.contains("exports no traces")), "{err}");
    let quiet = proxy_log("");
    assert!(!quiet.contains(OTLP_VAR), "{quiet}");

    let good = verify_receipt_file(&dir, "good.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let verify = |value: Option<&str>| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"));
        cmd.arg("verify").arg(&good).env_remove("RESEETZ_LOG_FORMAT").env_remove("RUST_LOG").env_remove(OTLP_VAR);
        if let Some(value) = value {
            cmd.env(OTLP_VAR, value);
        }
        let out = cmd.output().expect("reseetz verify");
        assert!(out.status.success(), "{}", verify_output_text(&out));
        (out.stdout, out.stderr)
    };
    assert_eq!(verify(Some("http://127.0.0.1:4318")), verify(None));
}

/// `reseetz proxy --help` lists every flag and its variable, and no flag takes the key itself.
#[test]
fn proxy_help_lists_every_flag() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).args(["proxy", "--help"]).output().expect("reseetz proxy --help");
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    for want in [
        "--listen",
        "RESEETZ_LISTEN",
        "127.0.0.1:8080",
        "--upstream",
        "RESEETZ_UPSTREAM",
        "https://api.anthropic.com",
        "--key-file",
        "RESEETZ_KEY_FILE",
        "--receipt-dir",
        "RESEETZ_RECEIPT_DIR",
        "--shutdown-timeout",
    ] {
        assert!(help.contains(want), "{want} missing from:\n{help}");
    }
    let key_flags: Vec<&str> = help.split_whitespace().filter(|w| w.starts_with("--key")).collect();
    assert!(key_flags.iter().all(|f| *f == "--key-file"), "the key is passed as a file only: {key_flags:?}");
}

/// Runs `reseetz verify` with `args`, reading nothing from the host: no `RESEETZ_*` log variable
/// is inherited.
#[cfg(unix)]
fn verify_command(args: &[&std::ffi::OsStr]) -> std::process::Output {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz"));
    cmd.arg("verify").args(args).stdin(std::process::Stdio::null());
    for var in ["RESEETZ_LOG_FORMAT", "RUST_LOG", OTLP_VAR] {
        cmd.env_remove(var);
    }
    cmd.output().expect("reseetz verify")
}

#[cfg(unix)]
fn verify_output_text(out: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

/// The decoded bytes of a golden receipt in docs/receipt-examples (stored as one line of hex).
#[cfg(unix)]
fn golden_receipt_bytes(file: &str) -> Vec<u8> {
    let text = repo_file(&format!("docs/receipt-examples/{file}"));
    text.trim()
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let s = std::str::from_utf8(pair).expect("hex is ASCII");
            u8::from_str_radix(s, 16).expect("hex")
        })
        .collect()
}

#[cfg(unix)]
fn verify_receipt_file(dir: &std::path::Path, name: &str, bytes: &[u8]) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).expect("write receipt copy");
    path
}

/// `reseetz verify path` fails, and its output carries the `reseetz-receipt` crate's reason for
/// these bytes, verbatim.
#[cfg(unix)]
fn assert_verify_rejects(path: &std::path::Path, bytes: &[u8]) {
    let expected = reseetz_receipt::Receipt::parse(bytes).expect_err("the crate rejects these bytes").to_string();
    let out = verify_command(&[path.as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "verify unexpectedly passed: {text}");
    assert!(text.contains(&expected), "reason {expected:?} missing from: {text}");
}

#[cfg(unix)]
fn cbor_head(out: &mut Vec<u8>, base: u8, n: u64) {
    if let Ok(b) = u8::try_from(n) {
        if b < 24 {
            out.push(base | b);
        } else {
            out.push(base | 0x18);
            out.push(b);
        }
    } else if let Ok(v) = u16::try_from(n) {
        out.push(base | 0x19);
        out.extend(v.to_be_bytes());
    } else if let Ok(v) = u32::try_from(n) {
        out.push(base | 0x1a);
        out.extend(v.to_be_bytes());
    } else {
        out.push(base | 0x1b);
        out.extend(n.to_be_bytes());
    }
}

#[cfg(unix)]
fn cbor_uint(out: &mut Vec<u8>, n: u64) {
    cbor_head(out, 0x00, n);
}

#[cfg(unix)]
fn cbor_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    cbor_head(out, 0x40, u64::try_from(bytes.len()).expect("length fits"));
    out.extend(bytes);
}

#[cfg(unix)]
fn cbor_text(out: &mut Vec<u8>, text: &str) {
    cbor_head(out, 0x60, u64::try_from(text.len()).expect("length fits"));
    out.extend(text.as_bytes());
}

/// A body encoded without the writer's checks (mirroring reseetz-receipt's test-only `Raw`):
/// valid, or with one extra capture field when `extra_capture_field` is set.
#[cfg(unix)]
fn verify_raw_body(extra_capture_field: bool) -> Vec<u8> {
    let mut out = Vec::new();
    cbor_head(&mut out, 0xa0, 3);
    cbor_uint(&mut out, 1);
    cbor_head(&mut out, 0xa0, if extra_capture_field { 7 } else { 6 });
    cbor_uint(&mut out, 1);
    cbor_text(&mut out, "POST");
    cbor_uint(&mut out, 2);
    cbor_text(&mut out, "/v1/messages");
    cbor_uint(&mut out, 3);
    cbor_uint(&mut out, 200);
    cbor_uint(&mut out, 4);
    cbor_uint(&mut out, 0);
    cbor_uint(&mut out, 5);
    cbor_uint(&mut out, 0);
    cbor_uint(&mut out, 6);
    cbor_uint(&mut out, 0);
    if extra_capture_field {
        cbor_uint(&mut out, 7);
        cbor_uint(&mut out, 0);
    }
    cbor_uint(&mut out, 2);
    cbor_uint(&mut out, 0);
    cbor_uint(&mut out, 3);
    cbor_head(&mut out, 0x80, 2);
    for kind in [1u64, 2] {
        cbor_head(&mut out, 0xa0, 2);
        cbor_uint(&mut out, 1);
        cbor_uint(&mut out, kind);
        cbor_uint(&mut out, 2);
        cbor_bytes(&mut out, &[0u8; 32]);
    }
    out
}

/// An envelope around `body_bytes`, validly signed under `version` with the seed-1 key, whatever
/// the body holds — so a rejection can only come from the rule under test.
#[cfg(unix)]
fn verify_sign_raw(body_bytes: &[u8], version: u64) -> Vec<u8> {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let mut signer = [0u8; 32];
    signer.copy_from_slice(pair.public_key().as_ref());
    let message = reseetz_receipt::signed_message(version, body_bytes);
    let mut signature = [0u8; 64];
    signature.copy_from_slice(pair.sign(&message).as_ref());
    let mut out = Vec::new();
    cbor_head(&mut out, 0xa0, 4);
    cbor_uint(&mut out, 1);
    cbor_uint(&mut out, version);
    cbor_uint(&mut out, 2);
    cbor_bytes(&mut out, body_bytes);
    cbor_uint(&mut out, 3);
    cbor_bytes(&mut out, &signer);
    cbor_uint(&mut out, 4);
    cbor_bytes(&mut out, &signature);
    out
}

/// The golden complete-exchange receipt verifies at the CLI, and the report names what was
/// checked (signature, structure, the seed-1 signer, the capture) and what was not.
#[cfg(unix)]
#[test]
fn verify_golden_complete_receipt_reports_checked_and_not_checked() {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let dir = scratch("verify-complete");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let signer_hex: String = pair.public_key().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    for want in [
        "valid",
        "signature and structure verified",
        signer_hex.as_str(),
        "POST",
        "/v1/messages",
        "200",
        "not checked",
        "signer trust",
        "provider proof",
    ] {
        assert!(stdout.contains(want), "{want:?} missing from:\n{stdout}");
    }
}

/// The golden truncated-exchange receipt verifies, and the report says it is truncated.
#[cfg(unix)]
#[test]
fn verify_golden_truncated_receipt_reports_truncated() {
    let dir = scratch("verify-truncated");
    let path = verify_receipt_file(&dir, "truncated-exchange.receipt", &golden_receipt_bytes("truncated-exchange.hex"));
    let out = verify_command(&[path.as_os_str()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(stdout.contains("valid") && stdout.contains("truncated"), "report missing verdict/truncated:\n{stdout}");
}

/// One flipped byte in a copy of the golden receipt (in its signature) is rejected at the CLI
/// with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_a_receipt_with_a_flipped_byte() {
    let dir = scratch("verify-flipped");
    let mut bytes = golden_receipt_bytes("complete-exchange.hex");
    let last = bytes.len().saturating_sub(1);
    bytes[last] ^= 0x01;
    let path = verify_receipt_file(&dir, "flipped.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A file cut in half is rejected at the CLI with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_a_truncated_file() {
    let dir = scratch("verify-half");
    let good = golden_receipt_bytes("complete-exchange.hex");
    let bytes = &good[..good.len() / 2];
    let path = verify_receipt_file(&dir, "half.receipt", bytes);
    assert_verify_rejects(&path, bytes);
}

/// An empty file is rejected at the CLI with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_an_empty_file() {
    let dir = scratch("verify-empty");
    let path = verify_receipt_file(&dir, "empty.receipt", &[]);
    assert_verify_rejects(&path, &[]);
}

/// An oversized input is rejected at the CLI with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_rejects_an_oversized_file() {
    let dir = scratch("verify-oversized");
    let bytes = vec![0u8; reseetz_receipt::MAX_RECEIPT_BYTES + 1];
    let path = verify_receipt_file(&dir, "oversized.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A validly signed version 2 receipt is rejected at the CLI: the reason names the version.
#[cfg(unix)]
#[test]
fn verify_rejects_an_unknown_version() {
    let dir = scratch("verify-version");
    let bytes = verify_sign_raw(&verify_raw_body(false), 2);
    let path = verify_receipt_file(&dir, "version-2.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A validly signed body with an extra capture field is rejected at the CLI: the reason names
/// the fields.
#[cfg(unix)]
#[test]
fn verify_rejects_an_unknown_field() {
    let dir = scratch("verify-field");
    let bytes = verify_sign_raw(&verify_raw_body(true), 1);
    let path = verify_receipt_file(&dir, "extra-field.receipt", &bytes);
    assert_verify_rejects(&path, &bytes);
}

/// A missing receipt file fails non-zero and the message names the path.
#[cfg(unix)]
#[test]
fn verify_missing_file_fails_and_names_the_path() {
    let dir = scratch("verify-missing");
    let missing = dir.join("no-such-receipt.bin");
    let out = verify_command(&[missing.as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "verify unexpectedly passed: {text}");
    assert!(text.contains("no-such-receipt.bin"), "path missing from: {text}");
}

/// `--require-provider-proof` on a good v1 receipt fails, naming the missing provider proof
/// (spec rule 9: a v1 receipt never carries one).
#[cfg(unix)]
#[test]
fn verify_require_provider_proof_rejects_a_good_receipt() {
    let dir = scratch("verify-proof");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--require-provider-proof".as_ref()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "verify unexpectedly passed: {text}");
    assert!(text.contains("provider proof"), "provider proof missing from: {text}");
}

/// `reseetz verify --help` exits 0 and documents the positional receipt path and the flag.
#[test]
fn verify_help_documents_the_receipt_path_and_flag() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_reseetz")).args(["verify", "--help"]).output().expect("reseetz verify --help");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("RECEIPT"), "positional missing from:\n{help}");
    assert!(help.contains("--require-provider-proof"), "flag missing from:\n{help}");
    assert!(help.contains("--chain"), "chain flag missing from:\n{help}");
    assert!(help.contains("--json"), "json flag missing from:\n{help}");
}

/// A 3-receipt chain (seq 0, 1, 2) written as `<seq>.receipt` files into `dir`, linked by
/// `prev`, with the given `refused` count on each receipt.
#[cfg(unix)]
fn verify_chain_files(dir: &std::path::Path, refused: [u64; 3]) -> Vec<std::path::PathBuf> {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let mut signer = [0u8; reseetz_receipt::SIGNER_LEN];
    signer.copy_from_slice(pair.public_key().as_ref());
    let mut prev = [0u8; reseetz_receipt::CHAIN_HASH_LEN];
    let mut paths = Vec::new();
    for (seq, refused) in refused.iter().enumerate() {
        let seq = u64::try_from(seq).expect("small seq");
        let body = reseetz_receipt::Body {
            capture: reseetz_receipt::Capture {
                method: "POST".into(),
                path: "/v1/messages".into(),
                status: 200,
                started_ns: 0,
                elapsed_ns: 0,
                flags: 0,
            },
            split: 0,
            parts: vec![
                reseetz_receipt::Part { kind: reseetz_receipt::PART_KIND_REQUEST_BODY, commitment: [0u8; 32] },
                reseetz_receipt::Part { kind: reseetz_receipt::PART_KIND_RESPONSE_BODY, commitment: [0u8; 32] },
            ],
            chain: Some(reseetz_receipt::ChainFields { seq, prev, refused: *refused }),
        };
        let receipt = reseetz_receipt::Receipt::build(&body, signer, |m| {
            let mut signature = [0u8; 64];
            signature.copy_from_slice(pair.sign(m).as_ref());
            signature
        })
        .expect("chain receipt builds");
        prev = receipt.chain_hash();
        paths.push(verify_receipt_file(dir, &format!("{seq:020}.receipt"), &receipt.encode()));
    }
    paths
}

/// `verify --chain` on a 3-chain whose last receipt records 2 refusals exits 0 and reports
/// the gap of 2 after seq 1.
#[cfg(unix)]
#[test]
fn verify_chain_reports_a_recorded_gap_and_exits_zero() {
    let dir = scratch("verify-chain-gap");
    verify_chain_files(dir.path(), [0, 0, 2]);
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str()]);
    let text = verify_output_text(&out);
    assert!(out.status.success(), "recorded gaps alone exit 0: {text}");
    for want in ["gap after seq 1: refused 2", "total refused: 2", "valid"] {
        assert!(text.contains(want), "{want:?} missing from:\n{text}");
    }
}

/// Deleting the middle receipt makes `verify --chain` exit non-zero and report the missing
/// seq and the broken link.
#[cfg(unix)]
#[test]
fn verify_chain_reports_a_missing_receipt_and_exits_nonzero() {
    let dir = scratch("verify-chain-missing");
    let paths = verify_chain_files(dir.path(), [0, 0, 0]);
    std::fs::remove_file(&paths[1]).expect("delete the middle receipt");
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "a dropped receipt must fail: {text}");
    for want in ["missing seq 1", "broken prev link at seq 2"] {
        assert!(text.contains(want), "{want:?} missing from:\n{text}");
    }
}

/// `--chain` together with the positional receipt is a usage error.
#[cfg(unix)]
#[test]
fn verify_chain_with_a_positional_receipt_is_a_usage_error() {
    let dir = scratch("verify-chain-conflict");
    let paths = verify_chain_files(dir.path(), [0, 0, 0]);
    let out = verify_command(&[paths[0].as_os_str(), "--chain".as_ref(), dir.path().as_os_str()]);
    let text = verify_output_text(&out);
    assert!(!out.status.success(), "--chain plus a positional receipt must fail: {text}");
}

/// Parses the JSON object `reseetz verify --json` prints on stdout.
#[cfg(unix)]
fn verify_json_stdout(out: &std::process::Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("stdout is not one JSON object ({e}):\n{}", verify_output_text(out)))
}

/// `verify <complete> --json` prints the full receipt object: capture fields, two parts, no
/// chain, and the checked/not-checked lists.
#[cfg(unix)]
#[test]
fn verify_json_reports_complete_receipt_fields() {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let dir = scratch("verify-json-complete");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--json".as_ref()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], true);
    assert_eq!(value["mode"], "receipt");
    assert_eq!(value["path"], path.display().to_string());
    assert_eq!(value["version"], 1);
    let pair = Ed25519KeyPair::from_seed_unchecked(&[1u8; 32]).expect("32-byte seed");
    let signer_hex: String = pair.public_key().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(value["signer"], signer_hex);
    assert_eq!(value["capture"]["method"], "POST");
    assert_eq!(value["capture"]["path"], "/v1/messages");
    assert_eq!(value["capture"]["status"], 200);
    assert_eq!(value["capture"]["truncated"], false);
    assert!(value["capture"]["started_ns"].as_u64().is_some());
    assert!(value["capture"]["elapsed_ns"].as_u64().is_some());
    assert_eq!(value["capture"]["flags"], 0);
    let parts = value["parts"].as_array().expect("parts array");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["index"], 0);
    assert_eq!(parts[0]["kind"], 1);
    assert_eq!(parts[0]["kind_name"], "request body");
    assert_eq!(parts[0]["commitment"].as_str().expect("commitment").len(), 64);
    assert_eq!(parts[1]["index"], 1);
    assert_eq!(parts[1]["kind"], 2);
    assert_eq!(parts[1]["kind_name"], "response body");
    assert!(value["chain"].is_null(), "v1 chain must be null: {}", value["chain"]);
    let checked = value["checked"].as_array().expect("checked array");
    assert!(checked.iter().any(|v| v == "signature and structure verified"));
    assert!(checked.iter().any(|v| v == "version, field rules and field ranges verified"));
    let not_checked = value["not_checked"].as_array().expect("not_checked array");
    assert_eq!(not_checked.len(), 4);
    assert!(not_checked.iter().any(|v| v.as_str().is_some_and(|s| s.contains("signer trust"))));
    assert!(not_checked.iter().any(|v| v.as_str().is_some_and(|s| s.contains("provider proof"))));
}

/// `verify <truncated> --json` reports the truncated flag in capture.
#[cfg(unix)]
#[test]
fn verify_json_reports_truncated_capture() {
    let dir = scratch("verify-json-truncated");
    let path = verify_receipt_file(&dir, "truncated-exchange.receipt", &golden_receipt_bytes("truncated-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--json".as_ref()]);
    assert!(out.status.success(), "{}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], true);
    assert_eq!(value["capture"]["truncated"], true);
    assert_eq!(value["capture"]["flags"], 1);
}

/// `verify <flipped> --json` fails non-zero and prints `valid: false` with the crate's reason.
#[cfg(unix)]
#[test]
fn verify_json_reports_rejection_reason() {
    let dir = scratch("verify-json-flipped");
    let mut bytes = golden_receipt_bytes("complete-exchange.hex");
    let last = bytes.len().saturating_sub(1);
    bytes[last] ^= 0x01;
    let expected = reseetz_receipt::Receipt::parse(&bytes).expect_err("the crate rejects these bytes").to_string();
    let path = verify_receipt_file(&dir, "flipped.receipt", &bytes);
    let out = verify_command(&[path.as_os_str(), "--json".as_ref()]);
    assert!(!out.status.success(), "a flipped receipt must fail: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let error = value["error"].as_str().expect("error string");
    assert!(error.contains(&expected), "reason {expected:?} missing from {error:?}");
}

/// `verify <missing> --json` fails non-zero and prints the path in the error.
#[cfg(unix)]
#[test]
fn verify_json_missing_file_reports_error() {
    let dir = scratch("verify-json-missing");
    let missing = dir.join("no-such-receipt.bin");
    let out = verify_command(&[missing.as_os_str(), "--json".as_ref()]);
    assert!(!out.status.success(), "a missing file must fail: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let error = value["error"].as_str().expect("error string");
    assert!(error.contains("no-such-receipt.bin"), "path missing from {error:?}");
}

/// `verify <good> --json --require-provider-proof` fails non-zero with the provider-proof error.
#[cfg(unix)]
#[test]
fn verify_json_require_provider_proof_reports_error() {
    let dir = scratch("verify-json-proof");
    let path = verify_receipt_file(&dir, "complete-exchange.receipt", &golden_receipt_bytes("complete-exchange.hex"));
    let out = verify_command(&[path.as_os_str(), "--json".as_ref(), "--require-provider-proof".as_ref()]);
    assert!(!out.status.success(), "provider proof must fail: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let error = value["error"].as_str().expect("error string");
    assert!(error.contains("provider proof"), "provider proof missing from {error:?}");
}

/// `verify --chain <dir> --json` on a gap chain exits 0 and reports the receipts, files, gap
/// and total refused.
#[cfg(unix)]
#[test]
fn verify_json_chain_reports_gap_and_exits_zero() {
    let dir = scratch("verify-json-chain-gap");
    let paths = verify_chain_files(dir.path(), [0, 0, 2]);
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str(), "--json".as_ref()]);
    assert!(out.status.success(), "recorded gaps alone exit 0: {}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], true);
    assert_eq!(value["mode"], "chain");
    assert_eq!(value["directory"], dir.path().display().to_string());
    assert_eq!(value["receipts"], 3);
    let files: Vec<String> = paths.iter().map(|path| path.display().to_string()).collect();
    assert_eq!(value["files"], serde_json::json!(files));
    assert_eq!(value["skipped"], serde_json::json!([]));
    assert_eq!(value["problems"], serde_json::json!([]));
    let gaps = value["gaps"].as_array().expect("gaps array");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0], serde_json::json!({"after_seq": 1, "seq": 2, "refused": 2}));
    assert_eq!(value["total_refused"], 2);
    assert_eq!(value["checked"].as_array().expect("checked").len(), 2);
    assert_eq!(value["not_checked"].as_array().expect("not_checked").len(), 4);
}

/// A torn newest receipt leaves a valid chain before it, and still fails `verify --chain`: both
/// reports name the file, the sequence in its name (`null` without one) and the crate's reason.
#[cfg(unix)]
#[test]
fn verify_json_chain_reports_receipts_that_do_not_verify_and_never_passes() {
    let dir = scratch("verify-json-chain-torn");
    let paths = verify_chain_files(dir.path(), [0, 0, 0]);
    let whole = std::fs::read(&paths[2]).expect("newest receipt");
    let half = &whole[..whole.len() / 2];
    std::fs::write(&paths[2], half).expect("tear the newest receipt");
    let unnumbered = verify_receipt_file(&dir, "copy.receipt", b"");
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str(), "--json".as_ref()]);
    assert_eq!(out.status.code(), Some(1), "{}", verify_output_text(&out));
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    assert_eq!(value["receipts"], 2);
    assert_eq!(value["files"].as_array().expect("files").len(), 4);
    assert_eq!(value["problems"], serde_json::json!([]), "the receipts that verify are a chain");
    let reason = |bytes: &[u8]| reseetz_receipt::Receipt::parse(bytes).expect_err("rejected").to_string();
    assert_eq!(
        value["skipped"],
        serde_json::json!([
            {"seq": 2, "path": paths[2].display().to_string(), "error": reason(half)},
            {"seq": null, "path": unnumbered.display().to_string(), "error": reason(b"")},
        ])
    );
}

/// `verify --chain <dir> --json` with the middle receipt deleted exits non-zero with the same
/// failure as text mode, and prints `valid: false` and the chain problems.
#[cfg(unix)]
#[test]
fn verify_json_chain_reports_invalid_chain() {
    let dir = scratch("verify-json-chain-missing");
    let paths = verify_chain_files(dir.path(), [0, 0, 0]);
    std::fs::remove_file(&paths[1]).expect("delete the middle receipt");
    let text_out = verify_command(&["--chain".as_ref(), dir.path().as_os_str()]);
    let out = verify_command(&["--chain".as_ref(), dir.path().as_os_str(), "--json".as_ref()]);
    assert!(!out.status.success(), "a dropped receipt must fail: {}", verify_output_text(&out));
    assert_eq!(out.status.code(), text_out.status.code(), "json and text modes exit alike");
    let value = verify_json_stdout(&out);
    assert_eq!(value["valid"], false);
    let problems = value["problems"].as_array().expect("problems array");
    assert!(!problems.is_empty(), "problems must be non-empty");
    assert!(problems.iter().any(|p| p.as_str().is_some_and(|s| s.contains("missing seq 1"))), "missing seq problem not in {problems:?}");
    assert!(problems.iter().any(|p| p.as_str().is_some_and(|s| s.contains("broken prev link"))), "broken link problem not in {problems:?}");
}
