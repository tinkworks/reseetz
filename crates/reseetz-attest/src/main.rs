//! reseetz-attest: sign and verify pre-push attestations (docs/attest.md).
//!
//!   reseetz-attest keygen KEYFILE
//!   reseetz-attest key [--commit C]
//!   reseetz-attest sign --key-file F --checks a,b --result pass|fail [--commit C]
//!   reseetz-attest verify --signers FILE --require a,b [--commit C] [--attestation FILE]
//!
//! Run inside the repository. `--commit` defaults to HEAD; `--attestation` to stdin.
//! Exit: 0 ok or verified, 1 rejected, 2 usage or I/O error.

use std::io::{Read as _, Write};
use std::path::Path;
use std::process::ExitCode;

use reseetz_attest::{Attestation, Signers, Statement, git, hex, public_key, statement::parse_checks, tools_hash, tree_key};

const USAGE: &str = "usage:
  reseetz-attest keygen KEYFILE
  reseetz-attest key [--commit C]
  reseetz-attest sign --key-file F --checks a,b --result pass|fail [--commit C]
  reseetz-attest verify --signers FILE --require a,b [--commit C] [--attestation FILE]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args, Path::new("."), &mut std::io::stdout().lock()) {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("reseetz-attest: {msg}");
            ExitCode::from(2)
        }
    }
}

/// Runs one command in `repo`, writing its result to `out`.
fn run(args: &[String], repo: &Path, out: &mut impl Write) -> Result<ExitCode, String> {
    let io = |e: std::io::Error| format!("output: {e}");
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    match cmd.as_str() {
        "keygen" => {
            let [path] = rest else { return Err(USAGE.to_owned()) };
            let key = reseetz_attest::generate().map_err(|e| e.to_string())?;
            write_private(Path::new(path), &key).map_err(|e| format!("{path}: {e}"))?;
            let public = public_key(&key).map_err(|e| e.to_string())?;
            writeln!(out, "{}", hex(&public)).map_err(io)?;
            eprintln!("reseetz-attest: wrote {path}; to sign for this repository, add a line to ci/attest-signers.txt:");
            eprintln!("{} <your name>", hex(&public));
            Ok(ExitCode::SUCCESS)
        }
        "key" => {
            let o = Opts::parse(rest, &["commit"])?;
            let entries = git::ls_tree(repo, o.get("commit").unwrap_or("HEAD")).map_err(|e| e.to_string())?;
            writeln!(out, "key {}\ntools {}", hex(&tree_key(&entries)), hex(&tools_hash(&entries))).map_err(io)?;
            Ok(ExitCode::SUCCESS)
        }
        "sign" => {
            let o = Opts::parse(rest, &["commit", "key-file", "checks", "result"])?;
            let key_file = o.need("key-file")?;
            let key = std::fs::read(key_file).map_err(|e| format!("{key_file}: {e}"))?;
            let checks = parse_checks(o.need("checks")?)?;
            let pass = match o.need("result")? {
                "pass" => true,
                "fail" => false,
                other => return Err(format!("--result: want pass or fail, got {other:?}")),
            };
            let entries = git::ls_tree(repo, o.get("commit").unwrap_or("HEAD")).map_err(|e| e.to_string())?;
            let st = Statement { key: tree_key(&entries), checks, tools: tools_hash(&entries), pass };
            let att = reseetz_attest::sign(&key, st).map_err(|e| format!("{key_file}: {e}"))?;
            write!(out, "{}", att.render()).map_err(io)?;
            Ok(ExitCode::SUCCESS)
        }
        "verify" => {
            let o = Opts::parse(rest, &["commit", "signers", "require", "attestation"])?;
            let signers_file = o.need("signers")?;
            let text = std::fs::read_to_string(signers_file).map_err(|e| format!("{signers_file}: {e}"))?;
            let signers = Signers::parse(&text).map_err(|e| format!("{signers_file}: {e}"))?;
            let required = match o.need("require")? {
                "" => Vec::new(),
                list => parse_checks(list)?,
            };
            let raw = match o.get("attestation") {
                None | Some("-") => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s).map_err(|e| format!("stdin: {e}"))?;
                    s
                }
                Some(f) => std::fs::read_to_string(f).map_err(|e| format!("{f}: {e}"))?,
            };
            let entries = git::ls_tree(repo, o.get("commit").unwrap_or("HEAD")).map_err(|e| e.to_string())?;
            let verdict = Attestation::parse(&raw).map_err(|e| e.to_string()).and_then(|att| {
                reseetz_attest::verify(&att, &tree_key(&entries), &tools_hash(&entries), &signers, &required).map_err(|r| r.to_string())
            });
            match verdict {
                Ok(v) => {
                    writeln!(out, "verified: signed by {}; checks {}", v.signer, v.checks.join(",")).map_err(io)?;
                    Ok(ExitCode::SUCCESS)
                }
                Err(why) => {
                    writeln!(out, "rejected: {why}").map_err(io)?;
                    Ok(ExitCode::from(1))
                }
            }
        }
        "-h" | "--help" | "help" => {
            writeln!(out, "{USAGE}").map_err(io)?;
            Ok(ExitCode::SUCCESS)
        }
        other => Err(format!("unknown command {other:?}\n{USAGE}")),
    }
}

/// `--name value` pairs, each name from `allowed`, at most once.
struct Opts(Vec<(String, String)>);

impl Opts {
    fn parse(args: &[String], allowed: &[&str]) -> Result<Self, String> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut it = args.iter();
        while let Some(flag) = it.next() {
            let name =
                flag.strip_prefix("--").filter(|n| allowed.contains(n)).ok_or_else(|| format!("unexpected argument {flag:?}\n{USAGE}"))?;
            let value = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
            if out.iter().any(|(n, _)| n == name) {
                return Err(format!("{flag} given twice"));
            }
            out.push((name.to_owned(), value.clone()));
        }
        Ok(Self(out))
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    fn need(&self, name: &str) -> Result<&str, String> {
        self.get(name).ok_or_else(|| format!("--{name} is required\n{USAGE}"))
    }
}

/// Writes a new file only its owner can read (on Unix); refuses to replace an existing one.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    opts.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn options_take_known_names_once() {
        let o = Opts::parse(&s(&["--commit", "abc", "--checks", "fmt"]), &["commit", "checks"]).expect("must succeed");
        assert_eq!(o.get("commit"), Some("abc"));
        assert!(o.need("result").is_err());
        assert!(Opts::parse(&s(&["--nope", "x"]), &["commit"]).is_err());
        assert!(Opts::parse(&s(&["--commit"]), &["commit"]).is_err());
        assert!(Opts::parse(&s(&["--commit", "a", "--commit", "b"]), &["commit"]).is_err());
    }

    #[expect(clippy::disallowed_methods, reason = "the test builds a real repository")]
    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .status()
            .expect("run git")
            .success();
        assert!(ok, "git {args:?}");
    }

    /// `run` and what it wrote.
    fn cli(repo: &Path, args: &[&str]) -> (Result<ExitCode, String>, String) {
        let mut out = Vec::new();
        let code = run(&s(args), repo, &mut out);
        (code, String::from_utf8(out).expect("utf-8 output"))
    }

    /// keygen, sign and verify through the CLI on a real repository: the signed commit verifies,
    /// the next commit is rejected, and bad input is a usage error.
    #[test]
    fn sign_then_verify_through_the_cli() {
        let dir = reseetz_testkit::Scratch::new("attest-cli");
        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).expect("mkdir");
        git(&repo, &["init", "-q"]);
        std::fs::write(repo.join("lib.rs"), "pub fn a() {}\n").expect("write");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "one"]);
        let p = |name: &str| dir.path().join(name).to_string_lossy().into_owned();

        let (code, public) = cli(&repo, &["keygen", &p("k.pk8")]);
        assert_eq!(code, Ok(ExitCode::SUCCESS));
        std::fs::write(p("signers"), format!("{} tester\n", public.trim())).expect("write signers");
        let (code, key) = cli(&repo, &["key"]);
        assert_eq!(code, Ok(ExitCode::SUCCESS));
        assert!(key.starts_with("key ") && key.contains("\ntools "), "{key}");

        let (code, att) = cli(&repo, &["sign", "--key-file", &p("k.pk8"), "--checks", "fmt,test", "--result", "pass"]);
        assert_eq!(code, Ok(ExitCode::SUCCESS));
        std::fs::write(p("att"), &att).expect("write attestation");
        let verify = ["verify", "--signers", &p("signers"), "--require", "test", "--attestation", &p("att")];
        let (code, said) = cli(&repo, &verify);
        assert_eq!((code, said.as_str()), (Ok(ExitCode::SUCCESS), "verified: signed by tester; checks fmt,test\n"));
        let (code, said) = cli(&repo, &["verify", "--signers", &p("signers"), "--require", "deny", "--attestation", &p("att")]);
        assert_eq!((code, said.as_str()), (Ok(ExitCode::from(1)), "rejected: checks not covered: deny\n"));

        std::fs::write(repo.join("lib.rs"), "pub fn b() {}\n").expect("write");
        git(&repo, &["commit", "-q", "-am", "two"]);
        let (code, said) = cli(&repo, &verify);
        assert_eq!(code, Ok(ExitCode::from(1)));
        assert!(said.starts_with("rejected: signed for another tree"), "{said}");

        std::fs::write(p("att"), "garbage\n").expect("write");
        assert_eq!(cli(&repo, &verify).0, Ok(ExitCode::from(1)), "an unparsable attestation is a rejection");
        assert!(cli(&repo, &["sign", "--key-file", &p("k.pk8"), "--checks", "fmt", "--result", "maybe"]).0.is_err());
        assert!(cli(&repo, &["sign", "--key-file", &p("signers"), "--checks", "fmt", "--result", "pass"]).0.is_err(), "not a key");
        assert!(cli(&repo, &["keygen", &p("k.pk8")]).0.is_err(), "keygen never replaces a key");
        assert!(cli(&repo, &["frobnicate"]).0.is_err());
        assert!(cli(&repo, &[]).0.is_err());
    }

    #[test]
    fn keygen_writes_a_private_key_once() {
        let dir = reseetz_testkit::Scratch::new("attest-keygen");
        let path = dir.path().join("k.pk8");
        write_private(&path, b"secret").expect("must succeed");
        assert!(write_private(&path, b"again").is_err(), "must not replace a key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(std::fs::metadata(&path).expect("must succeed").permissions().mode() & 0o777, 0o600);
        }
    }
}
