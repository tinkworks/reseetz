//! `reseetz verify`: check a receipt offline and report what was checked and what was not.
//!
//! All parsing and checking is the `reseetz-receipt` crate's (`Receipt::parse`, spec rules 1-8;
//! `verify_chain` for `--chain`); this command adds only the file reads, the rule 9
//! provider-proof policy (`--require-provider-proof`, which no receipt carries yet) and the
//! report. It reads no network and no clock: `started_ns` is printed as the signer's claim,
//! never judged.

use anyhow::Context as _;
use std::path::PathBuf;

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
}

pub(crate) fn run(a: Args) -> anyhow::Result<()> {
    if let Some(dir) = &a.chain {
        return run_chain(dir, a.require_provider_proof);
    }
    let Some(receipt_path) = &a.receipt else {
        anyhow::bail!("usage: reseetz verify <receipt> | reseetz verify --chain <dir>");
    };
    let bytes = std::fs::read(receipt_path).with_context(|| format!("cannot read receipt {}", receipt_path.display()))?;
    let receipt = reseetz_receipt::Receipt::parse(&bytes).map_err(|e| anyhow::anyhow!("{e}"))?;

    if a.require_provider_proof {
        anyhow::bail!("--require-provider-proof: this receipt carries no provider proof");
    }

    let capture = &receipt.body.capture;
    println!("valid: {}", receipt_path.display());
    println!("checked: signature and structure verified");
    println!("checked: version, field rules and field ranges verified");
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
    println!("not checked: signer trust (no trusted key was given; a valid signature by an unknown key proves only that key signed)");
    println!("not checked: provider proof (receipts carry none)");
    println!("not checked: disclosed parts (none were given to this command)");
    println!("not checked: time plausibility (started_ns is the signer's claim)");
    Ok(())
}

/// `reseetz verify --chain <dir>`: parse each `<dir>/*.receipt` in file-name order (a file
/// that fails to parse names itself and the crate's reason), then report every chain problem
/// and every recorded refusal gap. Exit 0 iff the chain is valid; recorded gaps alone are
/// valid and exit 0.
fn run_chain(dir: &std::path::Path, require_provider_proof: bool) -> anyhow::Result<()> {
    let entries = std::fs::read_dir(dir).with_context(|| format!("cannot read chain directory {}", dir.display()))?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot read chain directory {}", dir.display()))?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "receipt") {
            paths.push(path);
        }
    }
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let mut receipts = Vec::with_capacity(paths.len());
    for path in &paths {
        let bytes = std::fs::read(path).with_context(|| format!("cannot read receipt {}", path.display()))?;
        let receipt = reseetz_receipt::Receipt::parse(&bytes).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        receipts.push(receipt);
    }

    if require_provider_proof {
        anyhow::bail!("--require-provider-proof: this receipt carries no provider proof");
    }

    let report = reseetz_receipt::verify_chain(&receipts);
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
