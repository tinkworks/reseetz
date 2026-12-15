//! `reseetz verify`: check a receipt offline and report what was checked and what was not.
//!
//! All parsing and checking is the `reseetz-receipt` crate's (`Receipt::parse`, spec rules 1-8;
//! `verify_chain` for `--chain`); this command adds only the file reads, the rule 9
//! provider-proof policy (`--require-provider-proof`, which no receipt carries yet) and the
//! report. It reads no network and no clock: `started_ns` is printed as the signer's claim,
//! never judged.

use serde_json::{Value, json};
use std::path::PathBuf;

/// The checks a successful verification reports, in both the text and JSON reports.
const CHECKED: [&str; 2] = ["signature and structure verified", "version, field rules and field ranges verified"];
/// What verification never checks, in both the text and JSON reports.
const NOT_CHECKED: [&str; 4] = [
    "signer trust (no trusted key was given; a valid signature by an unknown key proves only that key signed)",
    "provider proof (receipts carry none)",
    "disclosed parts (none were given to this command)",
    "time plausibility (started_ns is the signer's claim)",
];

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The receipt file to verify. A file path; reading from stdin is not supported.
    #[arg(required_unless_present = "chain", conflicts_with = "chain")]
    receipt: Option<PathBuf>,
    /// Verify every `*.receipt` file in this directory as one signer's chain, in file-name
    /// order: sequence, prev links and recorded refusal gaps.
    #[arg(long)]
    chain: Option<PathBuf>,
    /// Fail unless the receipt carries a provider proof. Receipts carry none yet, so this
    /// always fails.
    #[arg(long)]
    require_provider_proof: bool,
    /// Print a JSON object instead of the text report.
    #[arg(long)]
    json: bool,
}

pub(crate) fn run(a: Args) -> anyhow::Result<()> {
    if let Some(dir) = &a.chain {
        return run_chain(dir, a.require_provider_proof, a.json);
    }
    let Some(receipt_path) = &a.receipt else {
        anyhow::bail!("usage: reseetz verify <receipt> | reseetz verify --chain <dir>");
    };
    let bytes = match std::fs::read(receipt_path) {
        Ok(bytes) => bytes,
        Err(e) => return fail(a.json, format!("cannot read receipt {}: {e}", receipt_path.display())),
    };
    let receipt = match reseetz_receipt::Receipt::parse(&bytes) {
        Ok(receipt) => receipt,
        Err(e) => return fail(a.json, e.to_string()),
    };

    if a.require_provider_proof {
        return fail(a.json, "--require-provider-proof: this receipt carries no provider proof".to_owned());
    }

    if a.json {
        println!("{}", serde_json::to_string_pretty(&receipt_json(receipt_path, &receipt))?);
        return Ok(());
    }

    let capture = &receipt.body.capture;
    println!("valid: {}", receipt_path.display());
    println!("checked: {}", CHECKED[0]);
    println!("checked: {}", CHECKED[1]);
    println!("version: {}", receipt.version);
    println!("signer: {}", hex(&receipt.signer));
    println!("method: {}", capture.method);
    println!("path: {}", capture.path);
    println!("status: {}", capture.status);
    println!("started_ns: {}", capture.started_ns);
    println!("elapsed_ns: {}", capture.elapsed_ns);
    if capture.flags & reseetz_receipt::FLAG_TRUNCATED != 0 {
        println!("flags: {} (truncated)", capture.flags);
    } else {
        println!("flags: {}", capture.flags);
    }
    println!("parts: {}", receipt.body.parts.len());
    for (index, part) in receipt.body.parts.iter().enumerate() {
        println!("part {index}: kind {} ({}); commitment present, contents not opened", part.kind, kind_name(part.kind));
    }
    match &receipt.body.chain {
        Some(chain) => {
            println!("chain seq: {}", chain.seq);
            println!("chain refused: {}", chain.refused);
        }
        None => println!("chain: none (version 1 receipt)"),
    }
    for line in NOT_CHECKED {
        println!("not checked: {line}");
    }
    Ok(())
}

/// The JSON object for a verified single receipt (`--json`).
fn receipt_json(receipt_path: &std::path::Path, receipt: &reseetz_receipt::Receipt) -> Value {
    let capture = &receipt.body.capture;
    let parts: Vec<Value> = receipt
        .body
        .parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            json!({
                "index": index,
                "kind": part.kind,
                "kind_name": kind_name(part.kind),
                "commitment": hex(&part.commitment),
            })
        })
        .collect();
    let chain = match &receipt.body.chain {
        Some(chain) => json!({
            "seq": chain.seq,
            "prev": hex(&chain.prev),
            "refused": chain.refused,
        }),
        None => Value::Null,
    };
    json!({
        "valid": true,
        "mode": "receipt",
        "path": receipt_path.display().to_string(),
        "version": receipt.version,
        "signer": hex(&receipt.signer),
        "capture": {
            "method": &capture.method,
            "path": &capture.path,
            "status": capture.status,
            "started_ns": capture.started_ns,
            "elapsed_ns": capture.elapsed_ns,
            "flags": capture.flags,
            "truncated": capture.flags & reseetz_receipt::FLAG_TRUNCATED != 0,
        },
        "parts": parts,
        "chain": chain,
        "checked": CHECKED,
        "not_checked": NOT_CHECKED,
    })
}

/// Reports a failure: with `--json`, prints `{"valid": false, "error": <message>}` to stdout
/// first; then returns the same error the text mode would, so stderr and the exit code match.
fn fail(json_output: bool, message: String) -> anyhow::Result<()> {
    if json_output {
        println!("{}", serde_json::to_string_pretty(&json!({"valid": false, "error": &message}))?);
    }
    Err(anyhow::anyhow!("{message}"))
}

/// `reseetz verify --chain <dir>`: parse each `<dir>/*.receipt` in file-name order (a file
/// that fails to parse names itself and the crate's reason), then report every chain problem
/// and every recorded refusal gap. Exit 0 iff the chain is valid; recorded gaps alone are
/// valid and exit 0.
fn run_chain(dir: &std::path::Path, require_provider_proof: bool, json_output: bool) -> anyhow::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => return fail(json_output, format!("cannot read chain directory {}: {e}", dir.display())),
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => return fail(json_output, format!("cannot read chain directory {}: {e}", dir.display())),
        };
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "receipt") {
            paths.push(path);
        }
    }
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let mut receipts = Vec::with_capacity(paths.len());
    for path in &paths {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) => return fail(json_output, format!("cannot read receipt {}: {e}", path.display())),
        };
        let receipt = match reseetz_receipt::Receipt::parse(&bytes) {
            Ok(receipt) => receipt,
            Err(e) => return fail(json_output, format!("{}: {e}", path.display())),
        };
        receipts.push(receipt);
    }

    if require_provider_proof {
        return fail(json_output, "--require-provider-proof: this receipt carries no provider proof".to_owned());
    }

    let report = reseetz_receipt::verify_chain(&receipts);
    if json_output {
        let files: Vec<String> = paths.iter().map(|path| path.display().to_string()).collect();
        let problems: Vec<String> = report.problems.iter().map(ToString::to_string).collect();
        let gaps: Vec<Value> =
            report.gaps.iter().map(|gap| json!({"after_seq": gap.after_seq, "seq": gap.seq, "refused": gap.refused})).collect();
        let value = json!({
            "valid": report.is_valid(),
            "mode": "chain",
            "directory": dir.display().to_string(),
            "receipts": receipts.len(),
            "files": files,
            "problems": problems,
            "gaps": gaps,
            "total_refused": report.total_refused,
            "checked": CHECKED,
            "not_checked": NOT_CHECKED,
        });
        println!("{}", serde_json::to_string_pretty(&value)?);
        return if report.is_valid() { Ok(()) } else { Err(anyhow::anyhow!("chain invalid: {} problem(s) found", report.problems.len())) };
    }
    println!("chain: {} receipts in {}", receipts.len(), dir.display());
    for gap in &report.gaps {
        match gap.after_seq {
            Some(after) => println!("gap after seq {after}: refused {}", gap.refused),
            None => println!("gap before seq {}: refused {}", gap.seq, gap.refused),
        }
    }
    println!("total refused: {}", report.total_refused);
    for problem in &report.problems {
        println!("problem: {problem}");
    }
    if report.is_valid() {
        println!(
            "valid: chain ({} receipts, {} recorded gap(s) totaling {} refused)",
            receipts.len(),
            report.gaps.len(),
            report.total_refused
        );
        Ok(())
    } else {
        anyhow::bail!("chain invalid: {} problem(s) found", report.problems.len())
    }
}

fn kind_name(kind: u64) -> &'static str {
    match kind {
        reseetz_receipt::PART_KIND_REQUEST_BODY => "request body",
        reseetz_receipt::PART_KIND_RESPONSE_BODY => "response body",
        reseetz_receipt::PART_KIND_SYSTEM_PROMPT => "system prompt",
        reseetz_receipt::PART_KIND_MESSAGE => "message",
        reseetz_receipt::PART_KIND_TOOL_CALL => "tool call",
        reseetz_receipt::PART_KIND_TOOL_RESULT => "tool result",
        reseetz_receipt::PART_KIND_RESPONSE_BLOCK => "response block",
        _ => "unknown kind",
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
