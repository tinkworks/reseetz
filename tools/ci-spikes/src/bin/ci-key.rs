//! Prints the `test` job's input key for a commit, and how long each part took.
//!
//!   ci-key [--commit REV] [--read-files] [--ls-tree FILE]
//!
//! Default: `git ls-tree -r` (blob ids only, no file reads). `--read-files` instead reads and
//! SHA-256-hashes every input file (the naive way, for comparison). `--ls-tree FILE` takes the
//! listing from a file (e.g. converted from the REST trees API) instead of running git.
use ci_spikes::key::{Entry, Spec, hex, key, parse_ls_tree};
use ring::digest::{SHA256, digest};
use std::time::Instant;

#[expect(clippy::disallowed_methods, reason = "how long each part took is half of the output, and git lists the files once")]
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let commit = opt("--commit").unwrap_or_else(|| "HEAD".into());
    let t0 = Instant::now();
    let listing = match opt("--ls-tree") {
        Some(f) => std::fs::read_to_string(f).expect("read listing"),
        None => {
            let out = std::process::Command::new("git").args(["ls-tree", "-r", "--full-tree", &commit]).output().expect("git");
            assert!(out.status.success(), "git ls-tree failed");
            String::from_utf8(out.stdout).expect("utf8")
        }
    };
    let t_list = t0.elapsed();
    let mut entries = parse_ls_tree(&listing);
    let spec = Spec::test_job();
    if args.iter().any(|a| a == "--read-files") {
        // Replace each blob id with SHA-256 of the file's bytes, read from the working tree.
        for e in &mut entries {
            if spec.is_input(&e.path) {
                let bytes = std::fs::read(&e.path).unwrap_or_default();
                e.blob = hex(digest(&SHA256, &bytes).as_ref());
            }
        }
    }
    let t_read = t0.elapsed();
    let external = [("image", std::env::var("ImageVersion").unwrap_or_default())];
    let ext: Vec<(&str, &str)> = external.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let k = key("test", &ext, &entries, &spec);
    let t_all = t0.elapsed();
    let inputs = entries.iter().filter(|e: &&Entry| spec.is_input(&e.path)).count();
    println!("{}", hex(&k));
    eprintln!(
        "files {} inputs {} | list {:.2} ms, read+hash {:.2} ms, key {:.2} ms, total {:.2} ms",
        entries.len(),
        inputs,
        t_list.as_secs_f64() * 1e3,
        (t_read - t_list).as_secs_f64() * 1e3,
        (t_all - t_read).as_secs_f64() * 1e3,
        t_all.as_secs_f64() * 1e3
    );
}
