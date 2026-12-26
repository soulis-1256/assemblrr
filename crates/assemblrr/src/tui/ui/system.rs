use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

use crate::tui::app::App;
use crate::tui::theme;

pub fn draw_system_tab(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(11), Constraint::Min(8)])
        .split(area);

    let ws_label = if app.ws_connected {
        Span::styled("Connected (live events)", Style::default().fg(theme::OK))
    } else {
        Span::styled("Reconnecting…", Style::default().fg(theme::WARN))
    };
    let svc_label = if app.daemon_service_installed {
        Span::styled("Installed (auto-start enabled)", Style::default().fg(theme::OK))
    } else {
        Span::styled("Not installed (manual daemon start)", Style::default().fg(theme::SUBTLE))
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

    let info_lines = vec![
        Line::from(vec![
            Span::styled(" Daemon:       ", Style::default().fg(theme::MUTED)),
            Span::styled(
                format!("assemblrr v{version} on http://127.0.0.1:{}", app.port),
                Style::default().fg(theme::TEXT).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(" Live Stream:  ", Style::default().fg(theme::MUTED)),
            ws_label,
        ]),
        Line::from(vec![
            Span::styled(" Auto-Start:   ", Style::default().fg(theme::MUTED)),
            svc_label,
        ]),
        Line::from(vec![
            Span::styled(" Config File:  ", Style::default().fg(theme::MUTED)),
            Span::styled(app.config_path.display().to_string(), Style::default().fg(theme::SUBTLE)),
        ]),
        Line::from(vec![
            Span::styled(" Stack Dir:    ", Style::default().fg(theme::MUTED)),
            Span::styled(install_dir, Style::default().fg(theme::SUBTLE)),
        ]),
        Line::from(vec![
            Span::styled(" Media Dir:    ", Style::default().fg(theme::MUTED)),
            Span::styled(media_dir, Style::default().fg(theme::SUBTLE)),
        ]),
        Line::from(""),
        theme::hint_line(&[
            ("i", "Install Auto-Start Service"),
            ("u", "Uninstall Service"),
            ("w", "Re-run Setup Wizard"),
        ]),
    ];

    let info = Paragraph::new(info_lines)
        .block(theme::panel("Daemon & Environment", true))
        .wrap(Wrap { trim: true });
    f.render_widget(info, chunks[0]);

    // Dynamic SSH port-forwarding helper for remote server operators
    let ssh_cmd = build_ssh_tunnel_command(app);
    let mut ssh_lines = vec![
        Line::from(Span::styled(
            " Running assemblrr on a remote server over SSH? Forward your active service ports locally:",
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
            " Quitting this TUI leaves both `assemblrr daemon` and your Docker containers running.",
            Style::default().fg(theme::MUTED),
        )),
    ];
    if let Some(st) = &app.stack_status {
        let urls: Vec<String> = st
            .services
            .iter()
            .filter_map(|s| s.ui_url.as_ref().map(|u| format!("{}: {}", s.name, u)))
            .collect();
        if !urls.is_empty() {
            ssh_lines.push(Line::from(""));
            ssh_lines.push(Line::from(Span::styled(
                format!(" Active WebUIs: {}", urls.join("  ·  ")),
                Style::default().fg(theme::SUBTLE),
            )));
        }
    }

    let ssh_box = Paragraph::new(ssh_lines)
        .block(theme::panel("SSH Remote Access Helper", false))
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
