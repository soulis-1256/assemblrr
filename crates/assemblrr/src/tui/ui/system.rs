use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::tui::app::App;
use crate::tui::theme;

pub fn draw_daemon_tab(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(10), Constraint::Min(7)])
        .split(area);

    let ws_label = if app.ws_connected {
        Span::styled("● Connected (live updates)", Style::default().fg(theme::OK))
    } else {
        Span::styled("◐ Reconnecting…", Style::default().fg(theme::WARN))
    };
    let svc_label = if app.daemon_service_installed {
        Span::styled("Enabled (starts on login)", Style::default().fg(theme::OK))
    } else {
        Span::styled("Off (manual start)", Style::default().fg(theme::SUBTLE))
    };

    let install_dir = app
        .health
        .as_ref()
        .and_then(|h| h.install_dir.clone())
        .unwrap_or_else(|| "—".to_string());
    let media_dir = app
        .health
        .as_ref()
        .and_then(|h| h.media_dir.clone())
        .unwrap_or_else(|| "—".to_string());
    let version = app
        .health
        .as_ref()
        .map(|h| h.version.as_str())
        .unwrap_or(env!("CARGO_PKG_VERSION"));

    let mut info_lines = vec![
        Line::from(vec![
            Span::styled(" Address:      ", Style::default().fg(theme::MUTED)),
            Span::styled(
                format!("http://127.0.0.1:{} (v{version})", app.port),
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Status:       ", Style::default().fg(theme::MUTED)),
            ws_label,
        ]),
        Line::from(vec![
            Span::styled(" Auto-Start:   ", Style::default().fg(theme::MUTED)),
            svc_label,
        ]),
        Line::from(vec![
            Span::styled(" Config File:  ", Style::default().fg(theme::MUTED)),
            Span::styled(
                app.config_path.display().to_string(),
                Style::default().fg(theme::SUBTLE),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Stack Folder: ", Style::default().fg(theme::MUTED)),
            Span::styled(install_dir, Style::default().fg(theme::SUBTLE)),
        ]),
        Line::from(vec![
            Span::styled(" Media Folder: ", Style::default().fg(theme::MUTED)),
            Span::styled(media_dir, Style::default().fg(theme::SUBTLE)),
        ]),
    ];

    if let Some(busy) = app.visible_busy_label() {
        info_lines.push(Line::from(Span::styled(
            format!(" {} {busy}", theme::spinner(app.tick)),
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )));
    }

    let info = Paragraph::new(info_lines)
        .block(theme::panel("Local Daemon", true))
        .wrap(Wrap { trim: true });
    f.render_widget(info, chunks[0]);

    let ssh_cmd = build_ssh_tunnel_command(app);
    let ssh_lines = vec![
        Line::from(Span::styled(
            " Managing a remote server over SSH? Forward your active web UIs to localhost:",
            Style::default().fg(theme::SUBTLE),
        )),
        Line::from(""),
        Line::from(Span::styled(
            format!(" {ssh_cmd}"),
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            " Closing this console leaves both the daemon and your Docker containers running.",
            Style::default().fg(theme::MUTED),
        )),
    ];

    let ssh_box = Paragraph::new(ssh_lines)
        .block(theme::panel("Remote SSH Access", false))
        .wrap(Wrap { trim: true });
    f.render_widget(ssh_box, chunks[1]);
}

pub fn build_ssh_tunnel_command(app: &App) -> String {
    let mut ports = Vec::new();
    if let Some(st) = &app.stack_status {
        for svc in &st.services {
            if let Some(url) = &svc.ui_url {
                if let Some(port) = url
                    .rsplit(':')
                    .next()
                    .and_then(|s| s.split('/').next())
                    .and_then(|p| p.parse::<u16>().ok())
                {
                    if !ports.contains(&port) {
                        ports.push(port);
                    }
                }
            }
        }
    }
    if ports.is_empty() {
        ports = vec![8096, 5055, 7878, 8989, 9696, 6767, 8081];
    }
    let flags: Vec<String> = ports
        .into_iter()
        .map(|p| format!("-L {p}:127.0.0.1:{p}"))
        .collect();
    format!("ssh {} user@your-server", flags.join(" "))
}
