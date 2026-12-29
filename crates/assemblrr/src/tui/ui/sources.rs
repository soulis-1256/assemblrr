use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use crate::tui::app::{App, SourcesKind};
use crate::tui::theme;

pub fn draw_sources_tab(f: &mut Frame, app: &App, area: Rect) {
    let src = &app.sources;
    let ready = src.active_ready();
    let loaded = src.active_loaded();

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(6),
            Constraint::Length(
                if ready && (src.active_dirty() || app.visible_busy_label().is_some()) {
                    1
                } else {
                    0
                },
            ),
        ])
        .split(area);

    // Sub-tab switcher bar (←/→, h/l, or Tab)
    let bar_inner_w = usize::from(chunks[0].width.saturating_sub(2));
    let compact_bar = bar_inner_w < 74;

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

    let idx_label = match (compact_bar, src.dirty_indexers) {
        (false, true) => " Indexers (Prowlarr) * ",
        (false, false) => " Indexers (Prowlarr) ",
        (true, true) => " Indexers* ",
        (true, false) => " Indexers ",
    };
    let sub_label = match (compact_bar, src.dirty_providers) {
        (false, true) => " Subtitle Providers (Bazarr) * ",
        (false, false) => " Subtitle Providers (Bazarr) ",
        (true, true) => " Subtitles* ",
        (true, false) => " Subtitles ",
    };

    let status_badge = match src.kind {
        SourcesKind::Indexers => {
            if src.prowlarr_ready {
                let text = if compact_bar {
                    format!(" ● {} on", src.selected_indexers.len())
                } else {
                    format!("  ● Ready ({} enabled)", src.selected_indexers.len())
                };
                Span::styled(text, Style::default().fg(theme::OK))
            } else if app.service_state("prowlarr") == Some("starting") {
                Span::styled(
                    format!(" {} Starting…", theme::spinner(app.tick)),
                    Style::default().fg(theme::WARN),
                )
            } else {
                Span::styled(" ○ Offline", Style::default().fg(theme::ERR))
            }
        }
        SourcesKind::SubtitleProviders => {
            if src.bazarr_ready {
                let text = if compact_bar {
                    format!(" ● {} on", src.selected_providers.len())
                } else {
                    format!("  ● Ready ({} enabled)", src.selected_providers.len())
                };
                Span::styled(text, Style::default().fg(theme::OK))
            } else if app.service_state("bazarr") == Some("starting") {
                Span::styled(
                    format!(" {} Starting…", theme::spinner(app.tick)),
                    Style::default().fg(theme::WARN),
                )
            } else {
                Span::styled(" ○ Offline", Style::default().fg(theme::ERR))
            }
        }
    };

    let sep = if compact_bar { "│" } else { " │ " };
    let mode_bar = Paragraph::new(Line::from(vec![
        Span::styled(idx_label, idx_style),
        Span::styled(sep, Style::default().fg(theme::MUTED)),
        Span::styled(sub_label, sub_style),
        status_badge,
    ]))
    .block(theme::panel("Sources", false));
    f.render_widget(mode_bar, chunks[0]);

    // Guard: when backing service isn't ready, show a clean status screen instead of search/table
    if !ready {
        let (service_id, service_name, noun) = match src.kind {
            SourcesKind::Indexers => ("prowlarr", "Prowlarr", "indexers"),
            SourcesKind::SubtitleProviders => ("bazarr", "Bazarr", "subtitle providers"),
        };
        let is_starting = app.service_state(service_id) == Some("starting");
        let lines = if !loaded && app.busy_label.is_some() {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!(" {} Checking {service_name}…", theme::spinner(app.tick)),
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                )),
            ]
        } else if is_starting {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!(" {} {service_name} is starting up…", theme::spinner(app.tick)),
                    Style::default()
                        .fg(theme::WARN)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    format!(" {noun} will load automatically as soon as {service_name} is healthy."),
                    Style::default().fg(theme::SUBTLE),
                )),
            ]
        } else {
            vec![
                Line::from(""),
                Line::from(Span::styled(
                    format!(" ○ {service_name} isn't running right now."),
                    Style::default()
                        .fg(theme::WARN)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    format!(
                        " Start your services to search and manage {noun}. Press 's' to start now or 'R' to retry."
                    ),
                    Style::default().fg(theme::SUBTLE),
                )),
            ]
        };
        let panel = Paragraph::new(lines)
            .block(theme::panel(service_name, true))
            .wrap(Wrap { trim: true });
        f.render_widget(panel, chunks[1]);
        return;
    }

    let body = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(4)])
        .split(chunks[1]);

    // Search input bar (only shown when backing service is ready)
    let search_inner_w = usize::from(body[0].width.saturating_sub(2));
    let q = src.active_query();
    let search_title = if src.searching {
        if search_inner_w >= 44 {
            "Search (Enter to search, Esc to cancel)"
        } else {
            "Search (Enter / Esc)"
        }
    } else if search_inner_w >= 44 {
        "Search (press '/' to search full catalog)"
    } else {
        "Search ('/' to search)"
    };
    let search_text = if src.searching {
        format!(
            " / {}",
            q.render_with_cursor_window(false, search_inner_w.saturating_sub(4))
        )
    } else if q.value.is_empty() {
        if search_inner_w >= 62 {
            " Showing configured sources — press '/' to search and add more".to_string()
        } else {
            " Configured sources — press '/' to search".to_string()
        }
    } else {
        theme::truncate_str(
            &format!(" Filter: {}  ('/' edit, 'c' clear)", q.value),
            search_inner_w,
        )
    };
    let search_bar = Paragraph::new(search_text)
        .style(Style::default().fg(if src.searching {
            theme::WARN
        } else {
            theme::SUBTLE
        }))
        .block(theme::panel(search_title, src.searching));
    f.render_widget(search_bar, body[0]);

    let tbl_inner_w = usize::from(body[1].width.saturating_sub(2));

    // Catalog table or clean empty state
    match src.kind {
        SourcesKind::Indexers => {
            if src.indexers.is_empty() {
                let msg = if q.value.trim().is_empty() {
                    " No indexers enabled yet. Press '/' to search and add your first indexer."
                        .to_string()
                } else {
                    format!(
                        " No indexers match '{}'. Press 'c' to clear the search.",
                        q.value.trim()
                    )
                };
                let empty = Paragraph::new(msg)
                    .style(Style::default().fg(theme::MUTED))
                    .block(theme::panel("Indexers", !src.searching))
                    .wrap(Wrap { trim: true });
                f.render_widget(empty, body[1]);
            } else {
                let wide = tbl_inner_w >= 66;
                let medium = tbl_inner_w >= 46;
                let (header, widths, name_w): (Row, Vec<Constraint>, usize) = if wide {
                    let nw = tbl_inner_w.saturating_sub(5 + 10 + 10 + 10 + 4).max(16);
                    (
                        Row::new(vec![" Use", "Indexer", "Protocol", "Privacy", "Status"]),
                        vec![
                            Constraint::Length(5),
                            Constraint::Min(16),
                            Constraint::Length(10),
                            Constraint::Length(10),
                            Constraint::Length(10),
                        ],
                        nw,
                    )
                } else if medium {
                    let nw = tbl_inner_w.saturating_sub(5 + 8 + 10 + 3).max(14);
                    (
                        Row::new(vec![" Use", "Indexer", "Proto", "Status"]),
                        vec![
                            Constraint::Length(5),
                            Constraint::Min(14),
                            Constraint::Length(8),
                            Constraint::Length(10),
                        ],
                        nw,
                    )
                } else {
                    let nw = tbl_inner_w.saturating_sub(5 + 10 + 2).max(12);
                    (
                        Row::new(vec![" Use", "Indexer", "Status"]),
                        vec![
                            Constraint::Length(5),
                            Constraint::Min(12),
                            Constraint::Length(10),
                        ],
                        nw,
                    )
                };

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
                            if entry.enabled {
                                "Active"
                            } else {
                                "Disabled"
                            }
                        } else {
                            "Available"
                        };
                        let use_cell = Span::styled(
                            format!(" {box_str}"),
                            Style::default().fg(if checked { theme::OK } else { theme::MUTED }),
                        );
                        let name_cell = Span::styled(
                            theme::truncate_str(&entry.name, name_w),
                            Style::default().fg(theme::TEXT),
                        );
                        let status_cell = Span::styled(
                            state_str,
                            Style::default().fg(if entry.configured {
                                theme::OK
                            } else {
                                theme::MUTED
                            }),
                        );
                        if wide {
                            Row::new(vec![
                                use_cell,
                                name_cell,
                                Span::styled(
                                    theme::truncate_str(&entry.protocol, 10),
                                    Style::default().fg(theme::ACCENT),
                                ),
                                Span::styled(
                                    theme::truncate_str(&entry.privacy, 10),
                                    Style::default().fg(theme::SUBTLE),
                                ),
                                status_cell,
                            ])
                        } else if medium {
                            Row::new(vec![
                                use_cell,
                                name_cell,
                                Span::styled(
                                    theme::truncate_str(&entry.protocol, 8),
                                    Style::default().fg(theme::ACCENT),
                                ),
                                status_cell,
                            ])
                        } else {
                            Row::new(vec![use_cell, name_cell, status_cell])
                        }
                    })
                    .collect();

                let mut state = TableState::default();
                state.select(Some(src.indexers_cursor.min(src.indexers.len() - 1)));
                let table = Table::new(rows, widths)
                    .header(
                        header.style(
                            Style::default()
                                .fg(theme::ACCENT)
                                .add_modifier(Modifier::BOLD),
                        ),
                    )
                    .row_highlight_style(theme::highlight_style())
                    .block(theme::panel("Indexers", !src.searching));
                f.render_stateful_widget(table, body[1], &mut state);
            }
        }
        SourcesKind::SubtitleProviders => {
            if src.providers.is_empty() {
                let msg = if q.value.trim().is_empty() {
                    " No subtitle providers enabled yet. Press '/' to search and add providers."
                        .to_string()
                } else {
                    format!(
                        " No subtitle providers match '{}'. Press 'c' to clear the search.",
                        q.value.trim()
                    )
                };
                let empty = Paragraph::new(msg)
                    .style(Style::default().fg(theme::MUTED))
                    .block(theme::panel("Subtitle Providers", !src.searching))
                    .wrap(Wrap { trim: true });
                f.render_widget(empty, body[1]);
            } else {
                let name_w = tbl_inner_w.saturating_sub(5 + 11 + 2).max(12);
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
                            Span::styled(
                                theme::truncate_str(&entry.name, name_w),
                                Style::default().fg(theme::TEXT),
                            ),
                            Span::styled(
                                if entry.enabled {
                                    "Enabled"
                                } else {
                                    "Available"
                                },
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
                state.select(Some(src.providers_cursor.min(src.providers.len() - 1)));
                let table = Table::new(
                    rows,
                    [
                        Constraint::Length(5),
                        Constraint::Min(12),
                        Constraint::Length(11),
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
                .block(theme::panel("Subtitle Providers", !src.searching));
                f.render_stateful_widget(table, body[1], &mut state);
            }
        }
    }

    if let Some(busy) = app.visible_busy_label() {
        let status = Paragraph::new(format!(" {} {busy}", theme::spinner(app.tick))).style(
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        );
        f.render_widget(status, chunks[2]);
    } else if src.active_dirty() {
        let status = Paragraph::new(" Unsaved selection — press Ctrl+S to save.").style(
            Style::default()
                .fg(theme::WARN)
                .add_modifier(Modifier::BOLD),
        );
        f.render_widget(status, chunks[2]);
    }
}
