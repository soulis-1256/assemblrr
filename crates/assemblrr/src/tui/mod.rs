pub mod api;
pub mod app;
pub mod form;
pub mod theme;
pub mod ui;

use std::io::{self, IsTerminal, Stdout};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;

use crate::cli::ensure_daemon_for_tui;
use crate::tui::api::{spawn_ws_listener, DaemonClient};
use crate::tui::app::{App, AppMsg};

struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
}

impl TerminalGuard {
    fn enter() -> Result<Self, String> {
        enable_raw_mode().map_err(|e| format!("Failed to enable raw terminal mode: {e}"))?;
        let mut stdout = io::stdout();
        if let Err(e) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(format!("Failed to enter alternate screen: {e}"));
        }
        let backend = CrosstermBackend::new(stdout);
        let terminal = Terminal::new(backend).map_err(|e| {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
            format!("Failed to initialize terminal: {e}")
        })?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        let _ = execute!(self.terminal.backend_mut(), LeaveAlternateScreen);
        let _ = self.terminal.show_cursor();
    }
}

fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        prev(info);
    }));
}

pub async fn run_tui(
    port: u16,
    config_path: &Path,
    state_dir: &Path,
    start_in_setup: bool,
) -> Result<(), String> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(
            "Interactive terminal (TTY) required for the assemblrr TUI. Use `assemblrr status`, `assemblrr start`, or `assemblrr --help` in non-interactive shells."
                .to_string(),
        );
    }

    let (health, token) = ensure_daemon_for_tui(port, config_path, state_dir).await?;
    let client = DaemonClient::new(port, state_dir.to_path_buf(), token)?;

    install_panic_hook();
    let mut guard = TerminalGuard::enter()?;

    let (tx, mut rx) = mpsc::unbounded_channel::<AppMsg>();
    let (ws_tx, mut ws_rx) = mpsc::unbounded_channel();
    let ws_handle = spawn_ws_listener(client.clone(), ws_tx);

    let mut app = App::new(
        port,
        PathBuf::from(config_path),
        health,
        start_in_setup,
        Some(client),
        Some(tx),
    );
    app.bootstrap();

    let mut events = EventStream::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(120));

    loop {
        guard
            .terminal
            .draw(|f| ui::draw(f, &app))
            .map_err(|e| format!("Terminal render error: {e}"))?;

        if app.should_quit {
            break;
        }

        tokio::select! {
            _ = ticker.tick() => {
                app.on_tick();
            }
            Some(msg) = rx.recv() => {
                app.handle_msg(msg);
            }
            Some(ws_ev) = ws_rx.recv() => {
                app.handle_msg(AppMsg::Ws(ws_ev));
            }
            maybe_ev = events.next() => {
                match maybe_ev {
                    Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                        app.handle_key(key);
                    }
                    Some(Ok(Event::Resize(_, _))) => {}
                    Some(Err(_)) | None => break,
                    _ => {}
                }
            }
        }
    }

    ws_handle.abort();
    Ok(())
}
