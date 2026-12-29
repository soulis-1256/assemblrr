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
            Constraint::Min(5),
        ])
        .split(area);

    // Speed limits bar
    let bar_inner_w = usize::from(chunks[0].width.saturating_sub(2));
    let top_spans = if act.limits_available {
        let dl_limit = format_limit(act.limits.download_bytes_per_sec);
        let ul_limit = format_limit(act.limits.upload_bytes_per_sec);
        if bar_inner_w >= 64 {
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
            vec![
                Span::styled(" DL: ", Style::default().fg(theme::MUTED)),
                Span::styled(
                    dl_limit,
                    Style::default()
                        .fg(theme::ACCENT_ALT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  UL: ", Style::default().fg(theme::MUTED)),
                Span::styled(
                    ul_limit,
                    Style::default()
                        .fg(theme::ACCENT_ALT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  (L: edit)", Style::default().fg(theme::SUBTLE)),
            ]
        }
    } else {
        vec![Span::styled(
            if bar_inner_w >= 50 {
                " qBittorrent offline — speed limits unavailable"
            } else {
                " qBittorrent offline"
            },
            Style::default().fg(theme::WARN),
        )]
    };
    let limits_bar =
        Paragraph::new(Line::from(top_spans)).block(theme::panel("Speed Limits", false));
    f.render_widget(limits_bar, chunks[0]);

    // Active downloads table
    let dl_focused = act.pane == ActivityPane::Downloads;
    let dl_inner_w = usize::from(chunks[1].width.saturating_sub(2));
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
        let wide = dl_inner_w >= 74;
        let medium = dl_inner_w >= 52;
        let (header, widths, title_w): (Row, Vec<Constraint>, usize) = if wide {
            let tw = dl_inner_w.saturating_sub(6 + 5 + 11 + 8 + 12 + 5).max(16);
            (
                Row::new(vec![" Type", "Title", "Done", "Speed", "ETA", "Status"]),
                vec![
                    Constraint::Length(6),
                    Constraint::Min(16),
                    Constraint::Length(5),
                    Constraint::Length(11),
                    Constraint::Length(8),
                    Constraint::Length(12),
                ],
                tw,
            )
        } else if medium {
            let tw = dl_inner_w.saturating_sub(5 + 10 + 11 + 3).max(14);
            (
                Row::new(vec![" Title", "Done", "Speed", "Status"]),
                vec![
                    Constraint::Min(14),
                    Constraint::Length(5),
                    Constraint::Length(10),
                    Constraint::Length(11),
                ],
                tw,
            )
        } else {
            let tw = dl_inner_w.saturating_sub(5 + 10 + 2).max(12);
            (
                Row::new(vec![" Title", "Done", "Speed"]),
                vec![
                    Constraint::Min(12),
                    Constraint::Length(5),
                    Constraint::Length(10),
                ],
                tw,
            )
        };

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
                let speed = theme::format_speed(d.speed_bytes_per_sec);
                if wide {
                    Row::new(vec![
                        Span::styled(format!(" {kind}"), Style::default().fg(theme::MUTED)),
                        Span::styled(
                            theme::truncate_str(label, title_w),
                            Style::default().fg(theme::TEXT),
                        ),
                        Span::styled(pct, Style::default().fg(theme::ACCENT_ALT)),
                        Span::styled(speed, Style::default().fg(theme::OK)),
                        Span::styled(
                            theme::format_eta(d.eta_seconds),
                            Style::default().fg(theme::SUBTLE),
                        ),
                        Span::styled(
                            theme::truncate_str(&d.status, 12),
                            Style::default().fg(theme::WARN),
                        ),
                    ])
                } else if medium {
                    Row::new(vec![
                        Span::styled(
                            theme::truncate_str(&format!(" {label}"), title_w),
                            Style::default().fg(theme::TEXT),
                        ),
                        Span::styled(pct, Style::default().fg(theme::ACCENT_ALT)),
                        Span::styled(speed, Style::default().fg(theme::OK)),
                        Span::styled(
                            theme::truncate_str(&d.status, 11),
                            Style::default().fg(theme::WARN),
                        ),
                    ])
                } else {
                    Row::new(vec![
                        Span::styled(
                            theme::truncate_str(&format!(" {label}"), title_w),
                            Style::default().fg(theme::TEXT),
                        ),
                        Span::styled(pct, Style::default().fg(theme::ACCENT_ALT)),
                        Span::styled(speed, Style::default().fg(theme::OK)),
                    ])
                }
            })
            .collect();

        let mut st = TableState::default();
        st.select(Some(act.dl_cursor.min(dl_rows.len() - 1)));
        let table = Table::new(dl_rows, widths)
            .header(
                header.style(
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
    let req_inner_w = usize::from(chunks[2].width.saturating_sub(2));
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
        let wide = req_inner_w >= 74;
        let medium = req_inner_w >= 52;
        let (header, widths, title_w, detail_w): (Row, Vec<Constraint>, usize, usize) = if wide {
            let tw = 22;
            let dw = req_inner_w.saturating_sub(6 + tw + 9 + 11 + 4).max(16);
            (
                Row::new(vec![" Type", "Title", "Scope", "Status", "Details"]),
                vec![
                    Constraint::Length(6),
                    Constraint::Length(tw as u16),
                    Constraint::Length(9),
                    Constraint::Length(11),
                    Constraint::Min(16),
                ],
                tw,
                dw,
            )
        } else if medium {
            let rem = req_inner_w.saturating_sub(11 + 2);
            let tw = (rem * 48 / 100).max(14);
            let dw = rem.saturating_sub(tw).max(12);
            (
                Row::new(vec![" Title", "Status", "Details"]),
                vec![
                    Constraint::Length(tw as u16),
                    Constraint::Length(11),
                    Constraint::Min(dw as u16),
                ],
                tw,
                dw,
            )
        } else {
            let tw = req_inner_w.saturating_sub(11 + 1).max(12);
            (
                Row::new(vec![" Title", "Status"]),
                vec![Constraint::Min(tw as u16), Constraint::Length(11)],
                tw,
                0,
            )
        };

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
                let compact_title = if !r.seasons.is_empty() {
                    format!(" {} ({scope})", r.title)
                } else {
                    format!(" {}", r.title)
                };
                if wide {
                    Row::new(vec![
                        Span::styled(format!(" {kind}"), Style::default().fg(theme::MUTED)),
                        Span::styled(
                            theme::truncate_str(&r.title, title_w),
                            Style::default().fg(theme::TEXT),
                        ),
                        Span::styled(
                            theme::truncate_str(&scope, 9),
                            Style::default().fg(theme::SUBTLE),
                        ),
                        Span::styled(
                            theme::truncate_str(&r.diagnostics.state, 11),
                            Style::default().fg(st_color),
                        ),
                        Span::styled(
                            theme::truncate_str(&r.diagnostics.summary, detail_w),
                            Style::default().fg(theme::SUBTLE),
                        ),
                    ])
                } else if medium {
                    Row::new(vec![
                        Span::styled(
                            theme::truncate_str(&compact_title, title_w),
                            Style::default().fg(theme::TEXT),
                        ),
                        Span::styled(
                            theme::truncate_str(&r.diagnostics.state, 11),
                            Style::default().fg(st_color),
                        ),
                        Span::styled(
                            theme::truncate_str(&r.diagnostics.summary, detail_w),
                            Style::default().fg(theme::SUBTLE),
                        ),
                    ])
                } else {
                    Row::new(vec![
                        Span::styled(
                            theme::truncate_str(&compact_title, title_w),
                            Style::default().fg(theme::TEXT),
                        ),
                        Span::styled(
                            theme::truncate_str(&r.diagnostics.state, 11),
                            Style::default().fg(st_color),
                        ),
                    ])
                }
            })
            .collect();

        let mut st = TableState::default();
        st.select(Some(act.req_cursor.min(req_rows.len() - 1)));
        let table = Table::new(req_rows, widths)
            .header(
                header.style(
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
        let rect = theme::modal_rect(54, 13, area);
        f.render_widget(Clear, rect);
        let block = theme::modal_block("Speed Limits (KB/s, 0 = Unlimited)", theme::ACCENT);
        let inner = block.inner(rect);
        f.render_widget(block, rect);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(1)])
            .split(inner);

        let dl_sel = modal.focus == 0;
        let ul_sel = modal.focus == 1;
        let field_avail = usize::from(chunks[0].width).saturating_sub(26).max(8);
        let dl_val = if dl_sel {
            modal.dl_kib.render_with_cursor_window(false, field_avail)
        } else {
            modal.dl_kib.value.clone()
        };
        let ul_val = if ul_sel {
            modal.ul_kib.render_with_cursor_window(false, field_avail)
        } else {
            modal.ul_kib.value.clone()
        };
        let compact_lbl = chunks[0].width < 40;
        let dl_lbl = if compact_lbl {
            "Download (KB/s): "
        } else {
            "Download limit (KB/s): "
        };
        let ul_lbl = if compact_lbl {
            "Upload (KB/s):   "
        } else {
            "Upload limit (KB/s):   "
        };
        let lines = vec![
            Line::from(""),
            Line::from(vec![
                Span::styled(
                    format!(" {} {dl_lbl}", if dl_sel { "▸" } else { " " }),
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
                    format!(" {} {ul_lbl}", if ul_sel { "▸" } else { " " }),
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
                " 0 = unlimited (e.g. 5120 = 5 MB/s). Ctrl+U clears.",
                Style::default().fg(theme::MUTED),
            )),
        ];
        let p = Paragraph::new(lines).wrap(Wrap { trim: true });
        f.render_widget(p, chunks[0]);

        let footer = theme::fit_hint_line(
            &[("Tab/↑↓", "Field"), ("Enter", "Save"), ("Esc", "Cancel")],
            chunks[1].width,
        );
        f.render_widget(Paragraph::new(footer), chunks[1]);
    }
}

fn format_limit(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        "Unlimited".to_string()
    } else {
        format!("{}/s", theme::format_bytes(bytes_per_sec))
    }
}
