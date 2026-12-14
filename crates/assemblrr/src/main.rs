mod cli;
mod daemon;

use std::path::PathBuf;

use assemblrr_core::config::{Config, DEFAULT_DAEMON_PORT};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "assemblrr",
    version,
    about = "User-level personal media stack daemon and CLI"
)]
struct Cli {
    /// Port for the local loopback daemon API (127.0.0.1:<port>)
    #[arg(long, env = "ASSEMBLRR_PORT", default_value_t = DEFAULT_DAEMON_PORT)]
    port: u16,

    /// Path to v2 config.toml
    #[arg(long, env = "ASSEMBLRR_CONFIG")]
    config: Option<PathBuf>,

    /// Path to state directory holding daemon.token (0600)
    #[arg(long, env = "ASSEMBLRR_STATE_DIR")]
    state_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Run the user-level HTTP + WebSocket daemon on 127.0.0.1
    Daemon,
    /// Show container health status from the running daemon
    Status,
    /// Start the Docker Compose stack via the daemon
    Start,
    /// Stop the Docker Compose stack via the daemon
    Stop,
    /// Restart the Docker Compose stack via the daemon
    Restart,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(Config::default_config_path);
    let state_dir = cli.state_dir.unwrap_or_else(Config::default_state_dir);

    let result = match cli.command {
        Commands::Daemon => daemon::run_daemon(cli.port, config_path, state_dir).await,
        Commands::Status => cli::cmd_status(cli.port, &state_dir).await,
        Commands::Start => cli::cmd_stack_action(cli.port, &state_dir, "start").await,
        Commands::Stop => cli::cmd_stack_action(cli.port, &state_dir, "stop").await,
        Commands::Restart => cli::cmd_stack_action(cli.port, &state_dir, "restart").await,
    };

    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
