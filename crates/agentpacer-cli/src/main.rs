//! Pure-Rust CLI entrypoint (`agentpacer`) for hook ingestion, status queries, and service control.

mod commands;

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
pub enum ProviderArg {
    Claude,
    Codex,
    Agy,
}

impl From<ProviderArg> for agentpacer_core::schema::ProviderId {
    fn from(value: ProviderArg) -> Self {
        match value {
            ProviderArg::Claude => Self::Claude,
            ProviderArg::Codex => Self::Codex,
            ProviderArg::Agy => Self::Agy,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum IngestProviderArg {
    Claude,
    Agy,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SetupTarget {
    Claude,
    ClaudeIde,
    Agy,
    AgyIde,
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
    /// Recommend which enabled provider to use next based on weekly pacing and runway.
    Recommend {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        live: bool,
        #[arg(long = "provider", value_enum)]
        providers: Vec<ProviderArg>,
        #[arg(long)]
        min_5h_pct: Option<f64>,
        #[arg(long)]
        min_7d_pct: Option<f64>,
        #[arg(long)]
        min_weekly_pace_ratio: Option<f64>,
        #[arg(long)]
        max_stale_seconds: Option<i64>,
    },
    /// Read statusLine hook JSON from stdin and update state.json atomically.
    Ingest {
        #[arg(value_enum)]
        provider: IngestProviderArg,
    },
    /// Handle an IDE/CLI Stop hook cleanly and nudge the local service asynchronously when due.
    Notify {
        #[arg(value_enum)]
        provider: IngestProviderArg,
    },
    /// Trigger zero-token active refresh via official CLI adapters.
    Refresh {
        #[arg(long, value_enum)]
        provider: Option<ProviderArg>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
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
        #[arg(long)]
        uninstall: bool,
    },
    /// Check installed CLI availability, hook wiring, and emit redacted diagnostics.
    Doctor {
        #[arg(long)]
        json: bool,
    },
}

fn main() {
    let cli = Cli::parse();

    let exit_code = match cli.command {
        Commands::Ingest { provider } => {
            commands::ingest::run(provider);
            0
        }
        Commands::Notify { provider } => {
            commands::notify::run(provider);
            0
        }
        Commands::Status {
            json,
            provider,
            refresh,
        } => commands::status::run(json, provider.map(Into::into), refresh),
        Commands::Recommend {
            json,
            live,
            providers,
            min_5h_pct,
            min_7d_pct,
            min_weekly_pace_ratio,
            max_stale_seconds,
        } => commands::recommend::run(commands::recommend::RecommendArgs {
            json,
            live,
            providers: providers.into_iter().map(Into::into).collect(),
            min_5h_pct,
            min_7d_pct,
            min_weekly_pace_ratio,
            max_stale_seconds,
        }),
        Commands::Setup {
            target,
            dry_run,
            uninstall,
        } => commands::setup::run(target, dry_run, uninstall),
        Commands::Doctor { json } => commands::doctor::run(json),
        Commands::Refresh {
            provider,
            force,
            json,
        } => commands::refresh::run(provider.map(Into::into), force, json),
        Commands::Serve { port, no_tray } => commands::serve::run(port, no_tray),
    };

    std::process::exit(exit_code);
}
