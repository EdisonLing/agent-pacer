//! Pure-Rust CLI entrypoint (`agentpacer`) for hook ingestion, status queries, and service control.

use agentpacer_server::DEFAULT_PORT;
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "agentpacer",
    version,
    about = "Zero-token AI quota dashboard, local service, and CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProviderArg {
    Claude,
    Codex,
    Agy,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum IngestProviderArg {
    Claude,
    Agy,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SetupTarget {
    Claude,
    Agy,
    Codex,
    Autostart,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print normalized usage, remaining time until reset, and freshness.
    Status {
        #[arg(long)]
        json: bool,
        #[arg(long, value_enum)]
        provider: Option<ProviderArg>,
        #[arg(long)]
        refresh: bool,
    },
    /// Read statusLine hook JSON from stdin and update state.json atomically.
    Ingest {
        #[arg(value_enum)]
        provider: IngestProviderArg,
    },
    /// Trigger zero-token active refresh via official CLI adapters.
    Refresh {
        #[arg(long, value_enum)]
        provider: Option<ProviderArg>,
        #[arg(long)]
        force: bool,
    },
    /// Start the loopback HTTP/SSE server and optional native tray UI.
    Serve {
        #[arg(long, default_value_t = DEFAULT_PORT)]
        port: u16,
        #[arg(long)]
        no_tray: bool,
    },
    /// Non-destructively configure hooks or login autostart.
    Setup {
        #[arg(value_enum)]
        target: SetupTarget,
        #[arg(long)]
        dry_run: bool,
    },
    /// Check installed CLI availability, hook wiring, and emit redacted diagnostics.
    Doctor {
        #[arg(long)]
        json: bool,
    },
}

fn main() {
    let cli = Cli::parse();

    let name = match cli.command {
        Commands::Status { .. } => "status",
        Commands::Ingest { .. } => "ingest",
        Commands::Refresh { .. } => "refresh",
        Commands::Serve { .. } => "serve",
        Commands::Setup { .. } => "setup",
        Commands::Doctor { .. } => "doctor",
    };

    eprintln!(
        "agentpacer `{name}` is not yet implemented (scheduled for Phase 1+ per docs/SPEC.md)."
    );
    std::process::exit(2);
}
