mod cli;
mod daemon;
mod tui;

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

use assemblrr_core::config::{Config, DEFAULT_DAEMON_PORT};
use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "assemblrr",
    version,
    about = "User-level personal media stack daemon, CLI, and terminal UI"
)]
struct Cli {
    /// Address for the daemon HTTP + WebSocket API (default 0.0.0.0; admin routes stay loopback-only)
    #[arg(long, global = true, env = "ASSEMBLRR_BIND", default_value_t = IpAddr::V4(Ipv4Addr::UNSPECIFIED))]
    bind: IpAddr,

    /// Port for the daemon HTTP + WebSocket API
    #[arg(long, global = true, env = "ASSEMBLRR_PORT", default_value_t = DEFAULT_DAEMON_PORT, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,

    /// Path to v2 config.toml
    #[arg(long, global = true, env = "ASSEMBLRR_CONFIG")]
    config: Option<PathBuf>,

    /// Path to state directory holding daemon.token (0600)
    #[arg(long, global = true, env = "ASSEMBLRR_STATE_DIR")]
    state_dir: Option<PathBuf>,

    /// Command to run (launches the interactive ratatui console when omitted)
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Launch the interactive ratatui terminal console (default when no subcommand is given)
    Tui,
    /// Open the interactive guided setup wizard in the terminal UI
    Setup,
    /// Run or manage the user-level HTTP + WebSocket daemon
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonCommand>,
    },
    /// Show Docker Compose stack container health status
    Status,
    /// Start the Docker Compose stack via the daemon
    #[command(visible_alias = "up")]
    Start,
    /// Stop the Docker Compose stack via the daemon (leaves daemon running)
    #[command(visible_alias = "down")]
    Stop,
    /// Restart the Docker Compose stack via the daemon
    Restart,
    /// Print recent container logs for a service via the daemon
    Logs {
        /// Container / service name (e.g. jellyfin, gluetun, radarr, seerr)
        service: String,
        /// Number of recent lines to display
        #[arg(long, default_value_t = 200)]
        tail: u32,
    },
}

#[derive(Debug, Subcommand)]
enum DaemonCommand {
    /// Run the daemon in the foreground (default when no subcommand is given)
    Run,
    /// Start the daemon in the background without installing a service
    #[command(visible_alias = "up")]
    Start,
    /// Gracefully stop the daemon without stopping the Docker stack
    #[command(visible_alias = "down")]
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
    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(Config::default_config_path);
    let state_dir = cli.state_dir.unwrap_or_else(Config::default_state_dir);

    let is_tui = matches!(cli.command, None | Some(Commands::Tui) | Some(Commands::Setup));
    if !is_tui {
        tracing_subscriber::fmt()
            .with_env_filter(
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
            )
            .init();
    }

    let result = match cli.command {
        None | Some(Commands::Tui) => {
            tui::run_tui(cli.port, &config_path, &state_dir, false).await
        }
        Some(Commands::Setup) => tui::run_tui(cli.port, &config_path, &state_dir, true).await,
        Some(Commands::Daemon { action }) => match action.unwrap_or(DaemonCommand::Run) {
            DaemonCommand::Run => {
                daemon::run_daemon(cli.bind, cli.port, config_path, state_dir).await
            }
            DaemonCommand::Start => {
                cli::cmd_daemon_start(cli.bind, cli.port, &config_path, &state_dir).await
            }
            DaemonCommand::Stop => cli::cmd_daemon_stop(cli.port, &state_dir).await,
            DaemonCommand::Status => cli::cmd_daemon_status(cli.port, &state_dir).await,
            DaemonCommand::Install => cli::cmd_daemon_install(cli.port, &state_dir).await,
            DaemonCommand::Uninstall => cli::cmd_daemon_uninstall(cli.port, &state_dir).await,
        },
        Some(Commands::Status) => cli::cmd_status(cli.port, &state_dir).await,
        Some(Commands::Start) => cli::cmd_stack_action(cli.port, &state_dir, "start").await,
        Some(Commands::Stop) => cli::cmd_stack_action(cli.port, &state_dir, "stop").await,
        Some(Commands::Restart) => cli::cmd_stack_action(cli.port, &state_dir, "restart").await,
        Some(Commands::Logs { service, tail }) => {
            cli::cmd_logs(cli.port, &state_dir, &service, tail).await
        }
    };

    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}
