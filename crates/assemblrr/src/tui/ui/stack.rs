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

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(if has_issues { 7 } else { 0 }),
        ])
        .split(area);

    draw_stack_summary(f, app, chunks[0]);
    draw_services_table(f, app, chunks[1]);
    if has_issues {
        draw_health_issues(f, app, chunks[2]);
    }
}

fn draw_stack_summary(f: &mut Frame, app: &App, area: Rect) {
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
            format!(
                "{} Starting up ({}/{} ready) — checks will update automatically",
                theme::spinner(app.tick),
                st.ready_count,
                st.total_count
            )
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
                "   Docker unavailable",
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

    let p = Paragraph::new(Line::from(spans)).block(theme::panel("Overview", false));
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

    let rows: Vec<Row> = status
        .services
        .iter()
        .map(|svc| {
            let (dot, color) = theme::state_badge(&svc.state, svc.ready);
            let label = theme::human_state_label(&svc.state, svc.ready);
            Row::new(vec![
                Span::styled(format!(" {dot} {}", svc.name), Style::default().fg(color)),
                Span::styled(label, Style::default().fg(color)),
                Span::styled(
                    svc.ui_url.clone().unwrap_or_else(|| "—".to_string()),
                    Style::default().fg(theme::ACCENT_ALT),
                ),
                Span::styled(
                    svc.detail.clone().unwrap_or_default(),
                    Style::default().fg(theme::SUBTLE),
                ),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(20),
            Constraint::Length(14),
            Constraint::Length(28),
            Constraint::Min(18),
        ],
    )
    .header(
        Row::new(vec![" Service", "Status", "Web UI", "Details"]).style(
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .row_highlight_style(theme::highlight_style())
    .block(theme::panel("Services", true));

    let mut state = TableState::default();
    if !status.services.is_empty() {
        state.select(Some(app.stack_selected.min(status.services.len() - 1)));
    }
    f.render_stateful_widget(table, area, &mut state);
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
        .wrap(Wrap { trim: true });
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
