#![forbid(unsafe_code)]

mod doctor;
mod fetch;
mod fs_tools;
mod mcp;
mod runner;

use anyhow::Result;
use clap::{Parser, Subcommand};

/// Fast macOS-native MCP server & command/web distiller for AI coding agents.
#[derive(Debug, Parser)]
#[command(name = "fastsh-mac", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start the MCP JSON-RPC 2.0 stdio server.
    Mcp,
    /// Run a single shell command with compact/budgeted output.
    Run {
        /// Command string to execute.
        cmd: String,
        /// Optional working directory.
        #[arg(long)]
        cwd: Option<String>,
        /// Compact repeated/blank lines.
        #[arg(long)]
        compact: bool,
    },
    /// Run macOS self-checks and micro-benchmarks.
    Doctor,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Mcp => mcp::serve_stdio().await,
        Commands::Run { cmd, cwd, compact } => {
            let opts = runner::RunOptions {
                cwd,
                compact,
                ..Default::default()
            };
            let res = runner::run_command(&cmd, &opts).await?;
            print!("{}", res.stdout);
            if !res.stderr.is_empty() {
                eprint!("{}", res.stderr);
            }
            std::process::exit(res.exit_code);
        }
        Commands::Doctor => doctor::run_doctor().await,
    }
}
