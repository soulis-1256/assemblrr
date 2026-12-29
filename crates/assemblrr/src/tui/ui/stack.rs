use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use crate::tui::app::App;
use crate::tui::theme;

pub fn draw_stack_tab(f: &mut Frame, app: &App, area: Rect) {
    if let Some(logs) = &app.logs_view {
        draw_logs_viewer(f, app, logs, area);
        return;
    }

    let settling = app.stack_any_starting();
    let has_issues = !settling
        && (app
            .stack_status
            .as_ref()
            .is_some_and(|s| !s.health_issues.is_empty())
            || !app.setup_warnings.is_empty());

    let overview_h = if area.height >= 16 { 3 } else { 1 };
    let warnings_h = if has_issues {
        let inner_w = area.width.saturating_sub(2).max(1);
        let needed = warning_visual_lines(app, inner_w);
        let max_h = (area.height / 3).clamp(3, 7);
        (needed as u16 + 2).clamp(3, max_h)
    } else {
        0
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(overview_h),
            Constraint::Min(5),
            Constraint::Length(warnings_h),
        ])
        .split(area);

    draw_stack_summary(f, app, chunks[0]);
    draw_services_table(f, app, chunks[1]);
    if has_issues {
        draw_health_issues(f, app, chunks[2]);
    }
}

fn warning_visual_lines(app: &App, inner_w: u16) -> usize {
    let w = usize::from(inner_w.max(1));
    let mut total = 0usize;
    for msg in &app.setup_warnings {
        let len = " [setup] ".chars().count() + msg.chars().count();
        total += len.max(1).div_ceil(w);
    }
    if let Some(st) = &app.stack_status {
        for issue in &st.health_issues {
            let len = issue.service.chars().count() + 4 + issue.message.chars().count();
            total += len.max(1).div_ceil(w);
        }
    }
    total.max(1)
}

fn draw_stack_summary(f: &mut Frame, app: &App, area: Rect) {
    let bordered = area.height >= 3;
    let inner_w = usize::from(if bordered {
        area.width.saturating_sub(2)
    } else {
        area.width
    });
    let compact = inner_w < 58;

    let mut spans = Vec::new();
    if let Some(st) = &app.stack_status {
        let any_starting = st.services.iter().any(|s| s.state == "starting");
        let ratio_color = if st.total_count > 0 && st.ready_count == st.total_count {
            theme::OK
        } else if st.ready_count > 0 || any_starting {
            theme::WARN
        } else {
            theme::ERR
        };
        let state_word = if st.total_count > 0 && st.ready_count == st.total_count {
            format!("All {} services healthy", st.total_count)
        } else if any_starting {
            if compact {
                format!(
                    "{} Starting ({}/{} ready)",
                    theme::spinner(app.tick),
                    st.ready_count,
                    st.total_count
                )
            } else {
                format!(
                    "{} Starting up ({}/{} ready) — updates automatically",
                    theme::spinner(app.tick),
                    st.ready_count,
                    st.total_count
                )
            }
        } else if st.ready_count == 0 {
            "Stopped".to_string()
        } else {
            format!("{}/{} services ready", st.ready_count, st.total_count)
        };

        spans.push(Span::styled(" Status: ", Style::default().fg(theme::MUTED)));
        spans.push(Span::styled(
            state_word,
            Style::default()
                .fg(ratio_color)
                .add_modifier(Modifier::BOLD),
        ));
        if !st.docker_available {
            spans.push(Span::styled(
                if compact {
                    " · No Docker"
                } else {
                    "   Docker unavailable"
                },
                Style::default().fg(theme::ERR).add_modifier(Modifier::BOLD),
            ));
        }
    } else {
        spans.push(Span::styled(
            format!(" {} Checking services…", theme::spinner(app.tick)),
            Style::default().fg(theme::ACCENT),
        ));
    }

    if let Some(busy) = app.visible_busy_label() {
        spans.push(Span::styled(
            format!("   {} {busy}", theme::spinner(app.tick)),
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let p = if bordered {
        Paragraph::new(Line::from(spans)).block(theme::panel("Overview", false))
    } else {
        Paragraph::new(Line::from(spans))
    };
    f.render_widget(p, area);
}

fn draw_services_table(f: &mut Frame, app: &App, area: Rect) {
    let Some(status) = &app.stack_status else {
        let p = Paragraph::new(format!(
            " {} Loading service status…",
            theme::spinner(app.tick)
        ))
        .style(Style::default().fg(theme::MUTED))
        .block(theme::panel("Services", true));
        f.render_widget(p, area);
        return;
    };

    let inner_w = usize::from(area.width.saturating_sub(2));
    let has_details = status
        .services
        .iter()
        .any(|s| s.detail.as_deref().is_some_and(|d| !d.trim().is_empty()));

    // Compute exact service-name column width so names like "qBittorrent" and
    // "Gluetun (VPN)" stay untruncated whenever space permits.
    let longest_name = status
        .services
        .iter()
        .map(|s| s.name.chars().count() + 3) // " ● " prefix
        .max()
        .unwrap_or(14);
    let longest_status = status
        .services
        .iter()
        .map(|s| theme::human_state_label(&s.state, s.ready).chars().count())
        .max()
        .unwrap_or(7)
        .max(7);

    let show_details_col = has_details && inner_w >= 68;
    let svc_w = if inner_w >= 54 {
        longest_name.clamp(14, 20)
    } else {
        longest_name.clamp(12, 16)
    };
    let status_w = (longest_status + 1).clamp(8, 12);

    let (header, constraints, url_w, detail_w): (Row, Vec<Constraint>, usize, usize) =
        if show_details_col {
            let rem = inner_w.saturating_sub(svc_w + status_w + 3);
            let uw = if rem >= 40 {
                23
            } else if rem >= 30 {
                16
            } else {
                8
            };
            let dw = rem.saturating_sub(uw).max(12);
            (
                Row::new(vec![" Service", "Status", "Web UI", "Details"]),
                vec![
                    Constraint::Length(svc_w as u16),
                    Constraint::Length(status_w as u16),
                    Constraint::Length(uw as u16),
                    Constraint::Min(dw as u16),
                ],
                uw,
                dw,
            )
        } else if inner_w >= 40 {
            let uw = inner_w.saturating_sub(svc_w + status_w + 2).max(6);
            (
                Row::new(vec![
                    " Service",
                    "Status",
                    if uw >= 12 { "Web UI" } else { "Port" },
                ]),
                vec![
                    Constraint::Length(svc_w as u16),
                    Constraint::Length(status_w as u16),
                    Constraint::Min(uw as u16),
                ],
                uw,
                0,
            )
        } else {
            // Ultra-narrow (< 42 cols total): prioritize Service + Status + :port.
            let uw = 6;
            let sw = 9;
            let nw = inner_w.saturating_sub(sw + uw + 2).max(10);
            (
                Row::new(vec![" Service", "Status", "Port"]),
                vec![
                    Constraint::Min(nw as u16),
                    Constraint::Length(sw as u16),
                    Constraint::Length(uw as u16),
                ],
                uw,
                0,
            )
        };

    let selected_idx = if status.services.is_empty() {
        None
    } else {
        Some(app.stack_selected.min(status.services.len() - 1))
    };

    // If Details column is hidden on a narrow terminal, surface the selected
    // service's detail cleanly in a 1-line strip below the table so nothing is lost.
    let selected_detail = if !show_details_col {
        selected_idx
            .and_then(|i| status.services.get(i))
            .and_then(|s| s.detail.as_deref())
            .map(str::trim)
            .filter(|d| !d.is_empty())
    } else {
        None
    };

    let rows: Vec<Row> = status
        .services
        .iter()
        .map(|svc| {
            let (dot, color) = theme::state_badge(&svc.state, svc.ready);
            let label = theme::human_state_label(&svc.state, svc.ready);
            let name_text = theme::truncate_str(&format!(" {dot} {}", svc.name), svc_w);
            let status_text = theme::truncate_str(label, status_w);
            let url_cell = match &svc.ui_url {
                Some(url) => Span::styled(
                    theme::compact_url(url, url_w),
                    Style::default().fg(theme::ACCENT_ALT),
                ),
                None if !show_details_col => {
                    if let Some(d) = svc.detail.as_deref().map(str::trim).filter(|d| !d.is_empty())
                    {
                        Span::styled(
                            theme::truncate_str(d, url_w),
                            Style::default().fg(theme::SUBTLE),
                        )
                    } else {
                        Span::styled("—", Style::default().fg(theme::MUTED))
                    }
                }
                None => Span::styled("—", Style::default().fg(theme::MUTED)),
            };

            if show_details_col {
                let det = svc
                    .detail
                    .as_deref()
                    .map(|d| theme::truncate_str(d, detail_w))
                    .unwrap_or_default();
                Row::new(vec![
                    Span::styled(name_text, Style::default().fg(color)),
                    Span::styled(status_text, Style::default().fg(color)),
                    url_cell,
                    Span::styled(det, Style::default().fg(theme::SUBTLE)),
                ])
            } else {
                Row::new(vec![
                    Span::styled(name_text, Style::default().fg(color)),
                    Span::styled(status_text, Style::default().fg(color)),
                    url_cell,
                ])
            }
        })
        .collect();

    let (table_area, detail_area) = if selected_detail.is_some() && area.height >= 8 {
        let split = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(1)])
            .split(area);
        (split[0], Some(split[1]))
    } else {
        (area, None)
    };

    let table = Table::new(rows, constraints)
        .header(
            header.style(
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
        )
        .row_highlight_style(theme::highlight_style())
        .block(theme::panel("Services", true));

    let mut state = TableState::default();
    state.select(selected_idx);
    f.render_stateful_widget(table, table_area, &mut state);

    if let (Some(det), Some(d_area)) = (selected_detail, detail_area) {
        let svc_name = selected_idx
            .and_then(|i| status.services.get(i))
            .map(|s| s.name.as_str())
            .unwrap_or("Service");
        let line = theme::truncate_str(&format!(" {svc_name}: {det}"), usize::from(d_area.width));
        f.render_widget(
            Paragraph::new(line).style(Style::default().fg(theme::SUBTLE)),
            d_area,
        );
    }
}

fn draw_health_issues(f: &mut Frame, app: &App, area: Rect) {
    let mut lines = Vec::new();
    for w in &app.setup_warnings {
        lines.push(Line::from(vec![
            Span::styled(
                " [setup] ",
                Style::default().fg(theme::WARN).add_modifier(Modifier::BOLD),
            ),
            Span::styled(w.clone(), Style::default().fg(theme::TEXT)),
        ]));
    }
    if let Some(st) = &app.stack_status {
        for issue in &st.health_issues {
            let color = if issue.severity.eq_ignore_ascii_case("error") {
                theme::ERR
            } else {
                theme::WARN
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!(" [{}] ", issue.service),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(issue.message.clone(), Style::default().fg(theme::TEXT)),
            ]));
        }
    }
    let p = Paragraph::new(lines)
        .block(theme::panel("Warnings", false))
        .wrap(Wrap { trim: false });
    f.render_widget(p, area);
}

fn wrapped_visual_line_count(lines: &[String], width: u16) -> usize {
    let w = usize::from(width.max(1));
    lines
        .iter()
        .map(|l| {
            let chars = l.chars().count();
            if chars == 0 {
                1
            } else {
                chars.div_ceil(w)
            }
        })
        .sum()
}

fn draw_logs_viewer(f: &mut Frame, app: &App, logs: &crate::tui::app::LogsViewState, area: Rect) {
    f.render_widget(Clear, area);
    let title = format!(
        "{} Logs (last {} lines){}",
        logs.service_name,
        logs.tail,
        if logs.loading { "  loading…" } else { "" }
    );
    let block = theme::panel(title, true);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let lines: Vec<Line> = if let Some(err) = &logs.error {
        vec![Line::from(Span::styled(
            err.clone(),
            Style::default().fg(theme::ERR),
        ))]
    } else if logs.lines.is_empty() {
        vec![Line::from(Span::styled(
            if logs.loading {
                format!(" {} Loading logs…", theme::spinner(app.tick))
            } else {
                "No log output.".to_string()
            },
            Style::default().fg(theme::MUTED),
        ))]
    } else {
        logs.lines.iter().map(|l| theme::colorize_log_line(l)).collect()
    };

    let visible_height = usize::from(inner.height);
    let visual_total = if logs.error.is_none() && !logs.lines.is_empty() {
        wrapped_visual_line_count(&logs.lines, inner.width)
    } else {
        lines.len()
    };
    let max_scroll = visual_total.saturating_sub(visible_height).min(u16::MAX as usize) as u16;
    logs.last_max_scroll.set(max_scroll);

    let scroll = if logs.follow_bottom {
        max_scroll
    } else {
        logs.scroll.min(max_scroll)
    };

    let p = Paragraph::new(lines)
        .scroll((scroll, 0))
        .wrap(Wrap { trim: false });
    f.render_widget(p, inner);
}
