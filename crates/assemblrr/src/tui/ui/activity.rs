use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use assemblrr_protocol::MediaType;

use crate::tui::app::{ActivityPane, App};
use crate::tui::theme;

pub fn draw_activity_tab(f: &mut Frame, app: &App, area: Rect) {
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
    let dl_limit = format_limit(act.limits.download_bytes_per_sec);
    let ul_limit = format_limit(act.limits.upload_bytes_per_sec);
    let mut top_spans = vec![
        Span::styled(" Speed Limits — Down: ", Style::default().fg(theme::MUTED)),
        Span::styled(dl_limit, Style::default().fg(theme::ACCENT_ALT).add_modifier(Modifier::BOLD)),
        Span::styled("  Up: ", Style::default().fg(theme::MUTED)),
        Span::styled(ul_limit, Style::default().fg(theme::ACCENT_ALT).add_modifier(Modifier::BOLD)),
        Span::raw("    "),
    ];
    top_spans.extend(theme::key_hint("L", "Edit Limits"));
    top_spans.extend(theme::key_hint("f", "Switch Pane"));
    top_spans.extend(theme::key_hint("R", "Refresh"));
    let limits_bar = Paragraph::new(Line::from(top_spans))
        .block(theme::panel("Transfer Limits (qBittorrent)", false));
    f.render_widget(limits_bar, chunks[0]);

    // Active downloads table
    let dl_focused = act.pane == ActivityPane::Downloads;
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
                Span::styled(theme::format_eta(d.eta_seconds), Style::default().fg(theme::SUBTLE)),
                Span::styled(d.status.clone(), Style::default().fg(theme::WARN)),
            ])
        })
        .collect();

    if dl_rows.is_empty() {
        let p = Paragraph::new(" No active downloads right now.")
            .style(Style::default().fg(theme::MUTED))
            .block(theme::panel("Active Downloads (0)", dl_focused));
        f.render_widget(p, chunks[1]);
    } else {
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
            format!("Active Downloads ({}) — 'c' cancel", act.downloads.len()),
            dl_focused,
        ));
        f.render_stateful_widget(table, chunks[1], &mut st);
    }

    // Pending requests table
    let req_focused = act.pane == ActivityPane::Requests;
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
                Span::styled(r.diagnostics.summary.clone(), Style::default().fg(theme::SUBTLE)),
            ])
        })
        .collect();

    if req_rows.is_empty() {
        let p = Paragraph::new(" No pending requests waiting for releases.")
            .style(Style::default().fg(theme::MUTED))
            .block(theme::panel("Pending Requests (0)", req_focused));
        f.render_widget(p, chunks[2]);
    } else {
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
            Row::new(vec![" Type", "Title", "Scope", "State", "Diagnostics"]).style(
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
        )
        .row_highlight_style(theme::highlight_style())
        .block(theme::panel(
            format!(
                "Pending Requests ({}) — 't' retry search, 'c' cancel",
                act.requests.requests.len()
            ),
            req_focused,
        ));
        f.render_stateful_widget(table, chunks[2], &mut st);
    }

    if let Some(modal) = &act.limits_modal {
        let rect = theme::centered_rect(54, 40, area);
        f.render_widget(Clear, rect);
        let block = theme::modal_block("Edit Transfer Speed Limits (KB/s, 0 = Unlimited)", theme::ACCENT);
        let inner = block.inner(rect);
        f.render_widget(block, rect);

        let dl_sel = modal.focus == 0;
        let ul_sel = modal.focus == 1;
        let lines = vec![
            Line::from(""),
            Line::from(vec![
                Span::styled(
                    if dl_sel { " ▸ Download limit (KB/s): " } else { "   Download limit (KB/s): " },
                    Style::default().fg(if dl_sel { theme::ACCENT_ALT } else { theme::TEXT }),
                ),
                Span::styled(
                    format!("{}{}", modal.dl_kib, if dl_sel { "▏" } else { "" }),
                    Style::default().fg(if dl_sel { theme::WARN } else { theme::TEXT }),
                ),
            ]),
            Line::from(""),
            Line::from(vec![
                Span::styled(
                    if ul_sel { " ▸ Upload limit (KB/s):   " } else { "   Upload limit (KB/s):   " },
                    Style::default().fg(if ul_sel { theme::ACCENT_ALT } else { theme::TEXT }),
                ),
                Span::styled(
                    format!("{}{}", modal.ul_kib, if ul_sel { "▏" } else { "" }),
                    Style::default().fg(if ul_sel { theme::WARN } else { theme::TEXT }),
                ),
            ]),
            Line::from(""),
            Line::from(Span::styled(
                " Enter 0 for unlimited. Example: 5120 = 5 MB/s.",
                Style::default().fg(theme::MUTED),
            )),
            Line::from(""),
            theme::hint_line(&[("Tab/↑↓", "Switch Field"), ("Enter", "Save"), ("Esc", "Cancel")]),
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
