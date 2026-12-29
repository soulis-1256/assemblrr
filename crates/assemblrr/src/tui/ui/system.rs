use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use assemblrr_protocol::ConnectedClient;

use crate::tui::app::App;
use crate::tui::theme;

pub fn draw_daemon_tab(f: &mut Frame, app: &App, area: Rect) {
    let inner_w = usize::from(area.width.saturating_sub(2)).max(1);
    let info_lines = build_daemon_info_lines(app, inner_w);
    let max_info_h = area.height.saturating_sub(8).max(5);
    let info_h = ((info_lines.len() as u16) + 2).min(max_info_h);
    let show_note = area.height >= info_h + 7;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(info_h),
            Constraint::Min(5),
            Constraint::Length(if show_note { 1 } else { 0 }),
        ])
        .split(area);

    let info_panel = Paragraph::new(info_lines).block(theme::panel("Daemon", false));
    f.render_widget(info_panel, chunks[0]);

    draw_connected_clients_panel(f, app, chunks[1]);

    if show_note {
        let note = if area.width >= 82 {
            " Closing this console leaves the daemon and containers running. Press 't' for SSH tunnel."
        } else if area.width >= 56 {
            " Daemon & containers stay running on exit · 't' SSH tunnel"
        } else {
            " Daemon keeps running on exit · 't' SSH tunnel"
        };
        let p = Paragraph::new(theme::truncate_str(note, usize::from(area.width)))
            .style(Style::default().fg(theme::MUTED));
        f.render_widget(p, chunks[2]);
    }
}

fn build_daemon_info_lines(app: &App, inner_w: usize) -> Vec<Line<'static>> {
    let compact = inner_w < 54;
    let label_w: usize = if compact { 9 } else { 13 };
    let val_w = inner_w.saturating_sub(label_w + 1).max(8);

    let kv = |label: &'static str, value: String, value_style: Style| {
        Line::from(vec![
            Span::styled(
                format!(" {:<width$}", label, width = label_w),
                Style::default().fg(theme::MUTED),
            ),
            Span::styled(theme::truncate_str(&value, val_w), value_style),
        ])
    };

    let version = app
        .daemon_info
        .as_ref()
        .map(|d| d.version.as_str())
        .or_else(|| app.health.as_ref().map(|h| h.version.as_str()))
        .unwrap_or(env!("CARGO_PKG_VERSION"));

    let bind_display = match &app.daemon_info {
        Some(d) => format!("{}:{}", d.bind_addr, d.daemon_port),
        None => format!("127.0.0.1:{}", app.port),
    };
    let listen_full = match &app.daemon_info {
        Some(d) if inner_w >= 64 => format!(
            "{bind_display}  (v{version} · up {})",
            theme::format_duration_short(d.uptime_secs)
        ),
        _ => format!("{bind_display} (v{version})"),
    };

    let mut lines = vec![kv(
        "Listen:",
        listen_full,
        Style::default()
            .fg(theme::TEXT)
            .add_modifier(Modifier::BOLD),
    )];

    // Reachable single-port Cinema URL for remote Desktop / Android Naelu clients
    if let Some(d) = &app.daemon_info {
        if !d.lan_addresses.is_empty() {
            let formatted: Vec<String> = d
                .lan_addresses
                .iter()
                .map(|ip| format!("http://{ip}:{}", d.daemon_port))
                .collect();
            let combined = formatted.join(" · ");
            if formatted.len() == 1 || combined.chars().count() <= val_w {
                lines.push(kv(
                    if compact { "Access:" } else { "Cinema URL:" },
                    combined,
                    Style::default().fg(theme::ACCENT_ALT),
                ));
            } else {
                lines.push(kv(
                    if compact { "LAN:" } else { "Cinema URL:" },
                    formatted[0].clone(),
                    Style::default().fg(theme::ACCENT_ALT),
                ));
                for ip in &d.lan_addresses[1..] {
                    let is_tailscale = ip
                        .parse::<std::net::Ipv4Addr>()
                        .is_ok_and(|v4| {
                            let [a, b, _, _] = v4.octets();
                            a == 100 && (64..=127).contains(&b)
                        });
                    let lbl = if is_tailscale {
                        "Tailscale:"
                    } else {
                        "Alt URL:"
                    };
                    lines.push(kv(
                        lbl,
                        format!("http://{ip}:{}", d.daemon_port),
                        Style::default().fg(theme::ACCENT_ALT),
                    ));
                }
            }
        } else if d.bind_addr == "127.0.0.1" || d.bind_addr == "::1" {
            lines.push(kv(
                if compact { "Access:" } else { "Cinema URL:" },
                format!("Loopback only ({}:{})", d.bind_addr, d.daemon_port),
                Style::default().fg(theme::SUBTLE),
            ));
        } else {
            lines.push(kv(
                if compact { "Access:" } else { "Cinema URL:" },
                format!("http://<host-ip>:{} (LAN / Tailscale)", d.daemon_port),
                Style::default().fg(theme::SUBTLE),
            ));
        }
    }

    // Stream + Auto-Start combined on one crisp row to save vertical space
    let (stream_dot, stream_text, stream_color) = if app.ws_connected {
        ("●", "Live", theme::OK)
    } else {
        ("◐", "Reconnecting…", theme::WARN)
    };
    let (auto_text, auto_color) = if app.daemon_service_installed {
        (
            if inner_w >= 68 {
                "Enabled (on login)"
            } else {
                "Enabled"
            },
            theme::OK,
        )
    } else {
        ("Off", theme::SUBTLE)
    };

    if inner_w >= 46 {
        let stream_label = if compact { "Stream:" } else { "TUI Stream:" };
        let gap = if inner_w >= 62 { "     " } else { "   " };
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {:<width$}", stream_label, width = label_w),
                Style::default().fg(theme::MUTED),
            ),
            Span::styled(
                format!("{stream_dot} {stream_text}"),
                Style::default().fg(stream_color),
            ),
            Span::styled(format!("{gap}Auto-Start: "), Style::default().fg(theme::MUTED)),
            Span::styled(auto_text, Style::default().fg(auto_color)),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {:<width$}", "Stream:", width = label_w),
                Style::default().fg(theme::MUTED),
            ),
            Span::styled(
                format!("{stream_dot} {stream_text}"),
                Style::default().fg(stream_color),
            ),
        ]));
        lines.push(Line::from(vec![
            Span::styled(
                format!(" {:<width$}", "Auto:", width = label_w),
                Style::default().fg(theme::MUTED),
            ),
            Span::styled(auto_text, Style::default().fg(auto_color)),
        ]));
    }

    let cfg_raw = app.config_path.display().to_string();
    let cfg_display = if cfg_raw.chars().count() > val_w {
        theme::shorten_home(&cfg_raw)
    } else {
        cfg_raw
    };
    lines.push(kv("Config:", cfg_display, Style::default().fg(theme::SUBTLE)));

    let install_raw = app
        .health
        .as_ref()
        .and_then(|h| h.install_dir.clone())
        .unwrap_or_else(|| "—".to_string());
    let media_raw = app
        .health
        .as_ref()
        .and_then(|h| h.media_dir.clone())
        .unwrap_or_else(|| "—".to_string());
    let install_display = if install_raw.chars().count() > val_w {
        theme::shorten_home(&install_raw)
    } else {
        install_raw
    };
    let media_display = if media_raw.chars().count() > val_w {
        theme::shorten_home(&media_raw)
    } else {
        media_raw
    };

    lines.push(kv(
        if compact { "Stack:" } else { "Stack Dir:" },
        install_display,
        Style::default().fg(theme::SUBTLE),
    ));
    lines.push(kv(
        if compact { "Media:" } else { "Media Dir:" },
        media_display,
        Style::default().fg(theme::SUBTLE),
    ));

    if let Some(busy) = app.visible_busy_label() {
        lines.push(Line::from(Span::styled(
            theme::truncate_str(&format!(" {} {busy}", theme::spinner(app.tick)), inner_w),
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )));
    }

    lines
}

fn format_role_label(role: &str) -> &'static str {
    match role {
        "local_admin" => "Local Admin",
        "admin" => "Admin",
        _ => "User",
    }
}

fn format_client_activity(client: &ConnectedClient) -> (String, ratatui::style::Color) {
    let dur = theme::format_duration_short(client.connected_secs);
    match client.transport.as_str() {
        "stream" => ("▶ stream".to_string(), theme::OK),
        "http" => (format!("http · {dur}"), theme::WARN),
        _ => (dur, theme::SUBTLE),
    }
}

fn draw_connected_clients_panel(f: &mut Frame, app: &App, area: Rect) {
    let inner_w = usize::from(area.width.saturating_sub(2));

    if app.daemon_info_unsupported {
        let p = Paragraph::new(vec![
            Line::from(Span::styled(
                " Live client tracking isn't available on this running daemon version.",
                Style::default().fg(theme::SUBTLE),
            )),
            Line::from(Span::styled(
                " Restart the daemon (`assemblrr daemon stop && assemblrr`) to enable it.",
                Style::default().fg(theme::MUTED),
            )),
        ])
        .block(theme::panel("Connected Clients", true))
        .wrap(Wrap { trim: true });
        f.render_widget(p, area);
        return;
    }

    let Some(info) = &app.daemon_info else {
        let p = Paragraph::new(format!(
            " {} Loading connected clients…",
            theme::spinner(app.tick)
        ))
        .style(Style::default().fg(theme::MUTED))
        .block(theme::panel("Connected Clients", true));
        f.render_widget(p, area);
        return;
    };

    let remote_count = info.clients.iter().filter(|c| !c.is_local).count();
    let title = if remote_count > 0 {
        format!(
            "Connected Clients ({} · {} remote)",
            info.clients.len(),
            remote_count
        )
    } else {
        format!("Connected Clients ({})", info.clients.len())
    };

    if info.clients.is_empty() {
        let p = Paragraph::new(" No active clients connected right now.")
            .style(Style::default().fg(theme::MUTED))
            .block(theme::panel(title, true));
        f.render_widget(p, area);
        return;
    }

    let wide = inner_w >= 72;
    let medium = inner_w >= 50;

    let (header, widths, user_w, client_w, addr_w): (Row, Vec<Constraint>, usize, usize, usize) =
        if wide {
            let uw = inner_w.saturating_sub(11 + 14 + 16 + 11 + 4).max(14);
            (
                Row::new(vec![" User", "Role", "Client", "Address", "Active"]),
                vec![
                    Constraint::Min(14),
                    Constraint::Length(11),
                    Constraint::Length(14),
                    Constraint::Length(16),
                    Constraint::Length(11),
                ],
                uw,
                14,
                16,
            )
        } else if medium {
            let uw = inner_w.saturating_sub(13 + 15 + 9 + 3).max(12);
            (
                Row::new(vec![" User", "Client", "Address", "Active"]),
                vec![
                    Constraint::Min(12),
                    Constraint::Length(13),
                    Constraint::Length(15),
                    Constraint::Length(9),
                ],
                uw,
                13,
                15,
            )
        } else {
            let uw = inner_w.saturating_sub(12 + 15 + 2).max(10);
            (
                Row::new(vec![" User", "Client", "Address"]),
                vec![
                    Constraint::Min(10),
                    Constraint::Length(12),
                    Constraint::Length(15),
                ],
                uw,
                12,
                15,
            )
        };

    let rows: Vec<Row> = info
        .clients
        .iter()
        .map(|c| {
            let (dot, dot_color) = match c.transport.as_str() {
                "stream" => ("▶", theme::OK),
                "http" => ("◐", theme::WARN),
                _ if !c.is_local => ("●", theme::ACCENT_ALT),
                _ => ("●", theme::OK),
            };
            let user_cell = Span::styled(
                theme::truncate_str(&format!(" {dot} {}", c.user), user_w),
                Style::default().fg(if c.is_local { theme::TEXT } else { dot_color }),
            );
            let client_cell = Span::styled(
                theme::truncate_str(&c.client, client_w),
                Style::default().fg(theme::ACCENT_ALT),
            );
            let addr_cell = Span::styled(
                theme::truncate_str(&c.peer_ip, addr_w),
                Style::default().fg(if c.is_local {
                    theme::SUBTLE
                } else {
                    theme::TEXT
                }),
            );
            let (act_text, act_color) = format_client_activity(c);
            let act_cell = Span::styled(act_text, Style::default().fg(act_color));

            if wide {
                Row::new(vec![
                    user_cell,
                    Span::styled(
                        format_role_label(&c.role),
                        Style::default().fg(if c.role == "user" {
                            theme::SUBTLE
                        } else {
                            theme::ACCENT
                        }),
                    ),
                    client_cell,
                    addr_cell,
                    act_cell,
                ])
            } else if medium {
                Row::new(vec![user_cell, client_cell, addr_cell, act_cell])
            } else {
                Row::new(vec![user_cell, client_cell, addr_cell])
            }
        })
        .collect();

    let table = Table::new(rows, widths)
        .header(
            header.style(
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
        )
        .row_highlight_style(theme::highlight_style())
        .block(theme::panel(title, true));

    let mut state = TableState::default();
    state.select(Some(
        app.daemon_clients_selected
            .min(info.clients.len().saturating_sub(1)),
    ));
    f.render_stateful_widget(table, area, &mut state);
}

pub fn draw_ssh_tunnel_modal(f: &mut Frame, app: &App, area: Rect) {
    let entries = collect_service_ports(app);
    let port_rows = if area.width >= 52 {
        entries.len().div_ceil(2)
    } else {
        entries.len()
    };
    let preferred_h = (port_rows + entries.len() + 12).clamp(16, 26) as u16;
    let rect = theme::modal_rect(66, preferred_h, area);
    f.render_widget(Clear, rect);

    let block = theme::modal_block("SSH Port Forwarding", theme::ACCENT);
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(inner);

    let mut lines = vec![
        Line::from(Span::styled(
            " Forward active web UIs to localhost:",
            Style::default().fg(theme::SUBTLE),
        )),
        Line::from(""),
        Line::from(Span::styled(
            " Active Web UI Ports",
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )),
    ];

    if chunks[0].width >= 48 {
        for pair in entries.chunks(2) {
            let mut spans = vec![
                Span::styled(
                    format!("  {:<13}", theme::truncate_str(&pair[0].0, 13)),
                    Style::default().fg(theme::TEXT),
                ),
                Span::styled(
                    format!(":{:<6}", pair[0].1),
                    Style::default().fg(theme::ACCENT_ALT),
                ),
            ];
            if let Some(second) = pair.get(1) {
                spans.push(Span::styled("   ", Style::default()));
                spans.push(Span::styled(
                    format!("{:<13}", theme::truncate_str(&second.0, 13)),
                    Style::default().fg(theme::TEXT),
                ));
                spans.push(Span::styled(
                    format!(":{}", second.1),
                    Style::default().fg(theme::ACCENT_ALT),
                ));
            }
            lines.push(Line::from(spans));
        }
    } else {
        for (name, port) in &entries {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:<15}", theme::truncate_str(name, 15)),
                    Style::default().fg(theme::TEXT),
                ),
                Span::styled(format!(":{port}"), Style::default().fg(theme::ACCENT_ALT)),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        " Command (press 'c' to copy one-liner)",
        Style::default()
            .fg(theme::ACCENT)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        "  ssh \\",
        Style::default()
            .fg(theme::ACCENT_ALT)
            .add_modifier(Modifier::BOLD),
    )));
    for (_, port) in &entries {
        lines.push(Line::from(Span::styled(
            format!("    -L {port}:127.0.0.1:{port} \\"),
            Style::default().fg(theme::TEXT),
        )));
    }
    lines.push(Line::from(Span::styled(
        "    user@your-server",
        Style::default()
            .fg(theme::ACCENT_ALT)
            .add_modifier(Modifier::BOLD),
    )));

    let wrap_w = usize::from(chunks[0].width.max(1));
    let visual_total: usize = lines
        .iter()
        .map(|l| l.width().max(1).div_ceil(wrap_w))
        .sum();
    let visible_h = usize::from(chunks[0].height);
    let max_scroll = visual_total
        .saturating_sub(visible_h)
        .min(u16::MAX as usize) as u16;
    app.ssh_modal_max_scroll.set(max_scroll);
    let scroll = app.ssh_modal_scroll.min(max_scroll);

    let body = Paragraph::new(lines)
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    f.render_widget(body, chunks[0]);

    let mut hints = vec![("c", "Copy Command")];
    if max_scroll > 0 {
        hints.push(("↑↓", "Scroll"));
    }
    hints.push(("Esc", "Close"));
    f.render_widget(
        Paragraph::new(theme::fit_hint_line(&hints, chunks[1].width)),
        chunks[1],
    );
}

pub fn collect_service_ports(app: &App) -> Vec<(String, u16)> {
    let mut entries: Vec<(String, u16)> = Vec::new();
    if let Some(st) = &app.stack_status {
        for svc in &st.services {
            if let Some(url) = &svc.ui_url {
                if let Some(port) = url
                    .rsplit(':')
                    .next()
                    .and_then(|s| s.split('/').next())
                    .and_then(|p| p.parse::<u16>().ok())
                {
                    if !entries.iter().any(|(_, p)| *p == port) {
                        entries.push((svc.name.clone(), port));
                    }
                }
            }
        }
    }
    if entries.is_empty() {
        entries = vec![
            ("Jellyfin".into(), 8096),
            ("Seerr".into(), 5055),
            ("Radarr".into(), 7878),
            ("Sonarr".into(), 8989),
            ("Prowlarr".into(), 9696),
            ("Bazarr".into(), 6767),
            ("qBittorrent".into(), 8081),
        ];
    }
    entries
}

pub fn build_ssh_tunnel_command(app: &App) -> String {
    let flags: Vec<String> = collect_service_ports(app)
        .into_iter()
        .map(|(_, p)| format!("-L {p}:127.0.0.1:{p}"))
        .collect();
    format!("ssh {} user@your-server", flags.join(" "))
}
