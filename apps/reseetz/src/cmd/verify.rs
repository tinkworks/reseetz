//! `reseetz verify`: check a v1 receipt offline and report what was checked and what was not.
//!
//! All parsing and checking is the `reseetz-receipt` crate's (`Receipt::parse`, spec rules 1-8);
//! this command adds only the file read, the rule 9 provider-proof policy (`--require-provider-proof`,
//! which no v1 receipt satisfies) and the report. It reads no network and no clock: `started_ns`
//! is printed as the signer's claim, never judged.

use anyhow::Context as _;
use std::path::PathBuf;

#[derive(clap::Args)]
pub(crate) struct Args {
    /// The receipt file to verify. A file path; reading from stdin is not supported.
    receipt: PathBuf,
    /// Fail unless the receipt carries a provider proof. Version 1 receipts never carry one,
    /// so this always fails on them.
    #[arg(long)]
    require_provider_proof: bool,
}

pub(crate) fn run(a: Args) -> anyhow::Result<()> {
    let bytes = std::fs::read(&a.receipt).with_context(|| format!("cannot read receipt {}", a.receipt.display()))?;
    let receipt = reseetz_receipt::Receipt::parse(&bytes).map_err(|e| anyhow::anyhow!("{e}"))?;

    if a.require_provider_proof {
        anyhow::bail!("--require-provider-proof: this v1 receipt carries no provider proof");
    }

    let capture = &receipt.body.capture;
    println!("valid: {}", a.receipt.display());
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
    println!("not checked: signer trust (no trusted key was given; a valid signature by an unknown key proves only that key signed)");
    println!("not checked: provider proof (v1 receipts carry none)");
    println!("not checked: disclosed parts (none were given to this command)");
    println!("not checked: time plausibility (started_ns is the signer's claim)");
    Ok(())
}

fn kind_name(kind: u64) -> &'static str {
    match kind {
        reseetz_receipt::PART_KIND_REQUEST_BODY => "request body",
        reseetz_receipt::PART_KIND_RESPONSE_BODY => "response body",
        _ => "unknown kind",
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
