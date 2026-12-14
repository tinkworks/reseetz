//! {{about}}

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "{{bin}}", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
