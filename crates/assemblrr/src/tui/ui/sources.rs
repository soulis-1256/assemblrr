use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Row, Table, TableState};
use ratatui::Frame;

use crate::tui::app::{App, SourcesKind};
use crate::tui::theme;

pub fn draw_sources_tab(f: &mut Frame, app: &App, area: Rect) {
    let src = &app.sources;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(2),
        ])
        .split(area);

    // Sub-mode switcher header
    let idx_style = if src.kind == SourcesKind::Indexers {
        Style::default()
            .fg(theme::ACCENT_ALT)
            .bg(theme::SURFACE_HL)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SUBTLE)
    };
    let sub_style = if src.kind == SourcesKind::SubtitleProviders {
        Style::default()
            .fg(theme::ACCENT_ALT)
            .bg(theme::SURFACE_HL)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SUBTLE)
    };

    let ready_badge = match src.kind {
        SourcesKind::Indexers => {
            if src.prowlarr_ready {
                Span::styled(
                    format!("  Prowlarr ready ({} selected)", src.selected_indexers.len()),
                    Style::default().fg(theme::OK),
                )
            } else {
                Span::styled(
                    "  Prowlarr not ready (start stack first)",
                    Style::default().fg(theme::WARN),
                )
            }
        }
        SourcesKind::SubtitleProviders => {
            if src.bazarr_ready {
                Span::styled(
                    format!("  Bazarr ready ({} selected)", src.selected_providers.len()),
                    Style::default().fg(theme::OK),
                )
            } else {
                Span::styled(
                    "  Bazarr not ready (start stack first)",
                    Style::default().fg(theme::WARN),
                )
            }
        }
    };

    let mode_bar = Paragraph::new(Line::from(vec![
        Span::styled(" [i] Indexers (Prowlarr) ", idx_style),
        Span::raw("  "),
        Span::styled(" [b] Subtitle Providers (Bazarr) ", sub_style),
        ready_badge,
    ]))
    .block(theme::panel("Sources & Providers", false));
    f.render_widget(mode_bar, chunks[0]);

    // Search input bar
    let search_title = if src.searching {
        "Search (typing — Enter to search, Esc to finish)"
    } else {
        "Search (press '/' to search full catalog)"
    };
    let search_text = if src.searching {
        format!(" / {}▏", src.query)
    } else if src.query.is_empty() {
        " Press '/' to search available entries (only configured sources shown by default)"
            .to_string()
    } else {
        format!(" Filter: {}  (press '/' to edit, 'c' to clear)", src.query)
    };
    let search_bar = Paragraph::new(search_text)
        .style(Style::default().fg(if src.searching {
            theme::WARN
        } else {
            theme::SUBTLE
        }))
        .block(theme::panel(search_title, src.searching));
    f.render_widget(search_bar, chunks[1]);

    // Catalog table
    match src.kind {
        SourcesKind::Indexers => {
            let rows: Vec<Row> = src
                .indexers
                .iter()
                .map(|entry| {
                    let checked = src
                        .selected_indexers
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&entry.name));
                    let box_str = if checked { "[x]" } else { "[ ]" };
                    let state_str = if entry.configured {
                        if entry.enabled { "active" } else { "disabled" }
                    } else {
                        "available"
                    };
                    Row::new(vec![
                        Span::styled(
                            format!(" {box_str}"),
                            Style::default().fg(if checked { theme::OK } else { theme::MUTED }),
                        ),
                        Span::styled(entry.name.clone(), Style::default().fg(theme::TEXT)),
                        Span::styled(entry.protocol.clone(), Style::default().fg(theme::ACCENT)),
                        Span::styled(entry.privacy.clone(), Style::default().fg(theme::SUBTLE)),
                        Span::styled(
                            state_str,
                            Style::default().fg(if entry.configured {
                                theme::OK
                            } else {
                                theme::MUTED
                            }),
                        ),
                    ])
                })
                .collect();

            let mut state = TableState::default();
            if !src.indexers.is_empty() {
                state.select(Some(src.cursor.min(src.indexers.len() - 1)));
            }
            let table = Table::new(
                rows,
                [
                    Constraint::Length(6),
                    Constraint::Min(24),
                    Constraint::Length(12),
                    Constraint::Length(12),
                    Constraint::Length(12),
                ],
            )
            .header(
                Row::new(vec![" Use", "Indexer", "Protocol", "Privacy", "Status"]).style(
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
            )
            .row_highlight_style(theme::highlight_style())
            .block(theme::panel("Prowlarr Indexers", !src.searching));
            f.render_stateful_widget(table, chunks[2], &mut state);
        }
        SourcesKind::SubtitleProviders => {
            let rows: Vec<Row> = src
                .providers
                .iter()
                .map(|entry| {
                    let checked = src
                        .selected_providers
                        .iter()
                        .any(|s| s.eq_ignore_ascii_case(&entry.name));
                    let box_str = if checked { "[x]" } else { "[ ]" };
                    Row::new(vec![
                        Span::styled(
                            format!(" {box_str}"),
                            Style::default().fg(if checked { theme::OK } else { theme::MUTED }),
                        ),
                        Span::styled(entry.name.clone(), Style::default().fg(theme::TEXT)),
                        Span::styled(
                            if entry.enabled { "enabled" } else { "available" },
                            Style::default().fg(if entry.enabled {
                                theme::OK
                            } else {
                                theme::MUTED
                            }),
                        ),
                    ])
                })
                .collect();

            let mut state = TableState::default();
            if !src.providers.is_empty() {
                state.select(Some(src.cursor.min(src.providers.len() - 1)));
            }
            let table = Table::new(
                rows,
                [
                    Constraint::Length(6),
                    Constraint::Min(28),
                    Constraint::Length(14),
                ],
            )
            .header(
                Row::new(vec![" Use", "Provider", "Status"]).style(
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
            )
            .row_highlight_style(theme::highlight_style())
            .block(theme::panel("Bazarr Subtitle Providers", !src.searching));
            f.render_stateful_widget(table, chunks[2], &mut state);
        }
    }

    let footer = if let Some(busy) = &app.busy_label {
        Paragraph::new(format!(" {} {busy}", theme::spinner(app.tick)))
            .style(Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD))
    } else if src.dirty {
        let mut spans = vec![Span::styled(
            " Unsaved selection  ",
            Style::default().fg(theme::WARN).add_modifier(Modifier::BOLD),
        )];
        spans.extend(theme::key_hint("Ctrl+S", "Save Selection"));
        spans.extend(theme::key_hint("Space", "Toggle"));
        spans.extend(theme::key_hint("/", "Search"));
        Paragraph::new(Line::from(spans))
    } else {
        Paragraph::new(theme::hint_line(&[
            ("/", "Search"),
            ("Space", "Toggle"),
            ("Ctrl+S", "Save"),
            ("i/b", "Switch"),
            ("R", "Refresh"),
        ]))
    };
    f.render_widget(footer, chunks[3]);
}
