use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use assemblrr_protocol::MediaType;

use crate::tui::app::{ActivityPane, App};
use crate::tui::theme;

pub fn draw_activity_tab(f: &mut Frame, app: &App, area: Rect) {
    // Honest offline/starting guard when download & *arr services aren't running
    if app.stack_status.is_some() && !app.activity_services_ready() {
        let starting = app.activity_services_starting();
        let lines = if starting {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!(" {} Media services are starting up…", theme::spinner(app.tick)),
                    Style::default()
                        .fg(theme::WARN)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    " Active downloads, pending requests, and speed limits will appear automatically once ready.",
                    Style::default().fg(theme::SUBTLE),
                )),
            ]
        } else {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    " ○ Media services are stopped.",
                    Style::default()
                        .fg(theme::WARN)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    " Start your services ('s') to view active downloads, pending requests, or adjust speed limits.",
                    Style::default().fg(theme::SUBTLE),
                )),
            ]
        };
        let panel = Paragraph::new(lines)
            .block(theme::panel("Activity", true))
            .wrap(Wrap { trim: true });
        f.render_widget(panel, area);
        return;
    }

    let act = &app.activity;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Percentage(48),
            Constraint::Min(8),
        ])
        .split(area);

    // Speed limits bar
    let top_spans = if act.limits_available {
        let dl_limit = format_limit(act.limits.download_bytes_per_sec);
        let ul_limit = format_limit(act.limits.upload_bytes_per_sec);
        vec![
            Span::styled(" Download: ", Style::default().fg(theme::MUTED)),
            Span::styled(
                dl_limit,
                Style::default()
                    .fg(theme::ACCENT_ALT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   Upload: ", Style::default().fg(theme::MUTED)),
            Span::styled(
                ul_limit,
                Style::default()
                    .fg(theme::ACCENT_ALT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   (press 'L' to edit)", Style::default().fg(theme::SUBTLE)),
        ]
    } else {
        vec![Span::styled(
            " qBittorrent offline — speed limits unavailable",
            Style::default().fg(theme::WARN),
        )]
    };
    let limits_bar =
        Paragraph::new(Line::from(top_spans)).block(theme::panel("Speed Limits", false));
    f.render_widget(limits_bar, chunks[0]);

    // Active downloads table
    let dl_focused = act.pane == ActivityPane::Downloads;
    if let Some(err) = &act.downloads_error {
        let p = Paragraph::new(format!(" Couldn't load downloads: {err}"))
            .style(Style::default().fg(theme::WARN))
            .block(theme::panel("Active Downloads", dl_focused))
            .wrap(Wrap { trim: true });
        f.render_widget(p, chunks[1]);
    } else if act.downloads.is_empty() {
        let p = Paragraph::new(" No active downloads right now.")
            .style(Style::default().fg(theme::MUTED))
            .block(theme::panel("Active Downloads (0)", dl_focused));
        f.render_widget(p, chunks[1]);
    } else {
        let dl_rows: Vec<Row> = act
            .downloads
            .iter()
            .map(|d| {
                let label = d
                    .media_title
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&d.title);
                let pct = format!("{:.0}%", d.percent.clamp(0.0, 100.0));
                let kind = match d.media_type {
                    MediaType::Movie => "Movie",
                    MediaType::Tv => "TV",
                };
                Row::new(vec![
                    Span::styled(format!(" {kind}"), Style::default().fg(theme::MUTED)),
                    Span::styled(label.to_string(), Style::default().fg(theme::TEXT)),
                    Span::styled(pct, Style::default().fg(theme::ACCENT_ALT)),
                    Span::styled(
                        theme::format_speed(d.speed_bytes_per_sec),
                        Style::default().fg(theme::OK),
                    ),
                    Span::styled(
                        theme::format_eta(d.eta_seconds),
                        Style::default().fg(theme::SUBTLE),
                    ),
                    Span::styled(d.status.clone(), Style::default().fg(theme::WARN)),
                ])
            })
            .collect();

        let mut st = TableState::default();
        st.select(Some(act.dl_cursor.min(dl_rows.len() - 1)));
        let table = Table::new(
            dl_rows,
            [
                Constraint::Length(7),
                Constraint::Min(24),
                Constraint::Length(6),
                Constraint::Length(12),
                Constraint::Length(9),
                Constraint::Length(14),
            ],
        )
        .header(
            Row::new(vec![" Type", "Title", "Done", "Speed", "ETA", "Status"]).style(
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
        )
        .row_highlight_style(theme::highlight_style())
        .block(theme::panel(
            format!("Active Downloads ({})", act.downloads.len()),
            dl_focused,
        ));
        f.render_stateful_widget(table, chunks[1], &mut st);
    }

    // Pending requests table
    let req_focused = act.pane == ActivityPane::Requests;
    if let Some(err) = &act.requests_error {
        let p = Paragraph::new(format!(" Couldn't load pending requests: {err}"))
            .style(Style::default().fg(theme::WARN))
            .block(theme::panel("Pending Requests", req_focused))
            .wrap(Wrap { trim: true });
        f.render_widget(p, chunks[2]);
    } else if act.requests.requests.is_empty() {
        let p = Paragraph::new(" No pending requests waiting for releases.")
            .style(Style::default().fg(theme::MUTED))
            .block(theme::panel("Pending Requests (0)", req_focused));
        f.render_widget(p, chunks[2]);
    } else {
        let req_rows: Vec<Row> = act
            .requests
            .requests
            .iter()
            .map(|r| {
                let kind = match r.media_type {
                    MediaType::Movie => "Movie",
                    MediaType::Tv => "TV",
                };
                let scope = if !r.seasons.is_empty() {
                    format!(
                        "S{}",
                        r.seasons
                            .iter()
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>()
                            .join(",S")
                    )
                } else {
                    "—".to_string()
                };
                let st_color = match r.diagnostics.state.as_str() {
                    "searching" => theme::ACCENT,
                    "blocked" => theme::ERR,
                    "unreleased" => theme::MUTED,
                    _ => theme::WARN,
                };
                Row::new(vec![
                    Span::styled(format!(" {kind}"), Style::default().fg(theme::MUTED)),
                    Span::styled(r.title.clone(), Style::default().fg(theme::TEXT)),
                    Span::styled(scope, Style::default().fg(theme::SUBTLE)),
                    Span::styled(r.diagnostics.state.clone(), Style::default().fg(st_color)),
                    Span::styled(
                        r.diagnostics.summary.clone(),
                        Style::default().fg(theme::SUBTLE),
                    ),
                ])
            })
            .collect();

        let mut st = TableState::default();
        st.select(Some(act.req_cursor.min(req_rows.len() - 1)));
        let table = Table::new(
            req_rows,
            [
                Constraint::Length(7),
                Constraint::Length(26),
                Constraint::Length(10),
                Constraint::Length(13),
                Constraint::Min(20),
            ],
        )
        .header(
            Row::new(vec![" Type", "Title", "Scope", "Status", "Details"]).style(
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
        )
        .row_highlight_style(theme::highlight_style())
        .block(theme::panel(
            format!("Pending Requests ({})", act.requests.requests.len()),
            req_focused,
        ));
        f.render_stateful_widget(table, chunks[2], &mut st);
    }

    if let Some(modal) = &act.limits_modal {
        let rect = theme::centered_rect(54, 40, area);
        f.render_widget(Clear, rect);
        let block = theme::modal_block("Speed Limits (KB/s, 0 = Unlimited)", theme::ACCENT);
        let inner = block.inner(rect);
        f.render_widget(block, rect);

        let dl_sel = modal.focus == 0;
        let ul_sel = modal.focus == 1;
        let dl_val = if dl_sel {
            modal.dl_kib.render_with_cursor(false)
        } else {
            modal.dl_kib.value.clone()
        };
        let ul_val = if ul_sel {
            modal.ul_kib.render_with_cursor(false)
        } else {
            modal.ul_kib.value.clone()
        };
        let lines = vec![
            Line::from(""),
            Line::from(vec![
                Span::styled(
                    if dl_sel {
                        " ▸ Download limit (KB/s): "
                    } else {
                        "   Download limit (KB/s): "
                    },
                    Style::default().fg(if dl_sel {
                        theme::ACCENT_ALT
                    } else {
                        theme::TEXT
                    }),
                ),
                Span::styled(
                    dl_val,
                    Style::default().fg(if dl_sel { theme::WARN } else { theme::TEXT }),
                ),
            ]),
            Line::from(""),
            Line::from(vec![
                Span::styled(
                    if ul_sel {
                        " ▸ Upload limit (KB/s):   "
                    } else {
                        "   Upload limit (KB/s):   "
                    },
                    Style::default().fg(if ul_sel {
                        theme::ACCENT_ALT
                    } else {
                        theme::TEXT
                    }),
                ),
                Span::styled(
                    ul_val,
                    Style::default().fg(if ul_sel { theme::WARN } else { theme::TEXT }),
                ),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                " Enter 0 for unlimited (e.g. 5120 = 5 MB/s). Ctrl+U clears the field.",
                Style::default().fg(theme::MUTED),
            )),
            Line::from(""),
            theme::hint_line(&[
                ("Tab/↑↓", "Field"),
                ("Enter", "Save"),
                ("Esc", "Cancel"),
            ]),
        ];
        let p = Paragraph::new(lines).wrap(Wrap { trim: true });
        f.render_widget(p, inner);
    }
}

fn format_limit(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        "Unlimited".to_string()
    } else {
        format!("{}/s", theme::format_bytes(bytes_per_sec))
    }
}
