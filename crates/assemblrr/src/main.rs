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
    /// Run or manage the user-level HTTP + WebSocket daemon on 127.0.0.1
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonCommand>,
    },
    /// Show Docker Compose stack container health status
    Status,
    /// Start the Docker Compose stack via the daemon
    Start,
    /// Stop the Docker Compose stack via the daemon (leaves daemon running)
    #[command(visible_alias = "down")]
    Stop,
    /// Restart the Docker Compose stack via the daemon
    Restart,
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Run the daemon in the foreground (default when no subcommand is given)
    Run,
    /// Gracefully stop the running daemon
    Stop,
    /// Check daemon reachability and token authentication without waking Docker
    Status,
    /// Install and enable the user-level background daemon service
    Install,
    /// Stop and remove the user-level background daemon service
    Uninstall,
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
        Commands::Daemon { action } => match action.unwrap_or(DaemonCommand::Run) {
            DaemonCommand::Run => daemon::run_daemon(cli.port, config_path, state_dir).await,
            DaemonCommand::Stop => cli::cmd_daemon_stop(cli.port, &state_dir).await,
            DaemonCommand::Status => cli::cmd_daemon_status(cli.port, &state_dir).await,
            DaemonCommand::Install => cli::cmd_daemon_install().await,
            DaemonCommand::Uninstall => cli::cmd_daemon_uninstall(cli.port, &state_dir).await,
        },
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
