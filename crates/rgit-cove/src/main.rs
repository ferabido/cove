//! The `rgit-cove` command.

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "rgit-cove", version = rgit_cove::VERSION, about = "A software forge on the rgit library")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the server (the default when no command is given).
    Serve,
}

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => std::process::ExitCode::SUCCESS,
    }
}
