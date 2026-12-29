use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Clear, Gauge, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::Frame;

use assemblrr_protocol::FieldType;

use crate::tui::app::{App, ApplyProgressState};
use crate::tui::form::{PickerKind, SchemaForm};
use crate::tui::theme;

pub fn draw_setup_wizard(f: &mut Frame, app: &App, area: Rect) {
    let Some(form) = &app.wizard_form else {
        let loading = Paragraph::new(format!(" {} Loading setup…", theme::spinner(app.tick)))
            .style(Style::default().fg(theme::ACCENT))
            .block(theme::panel("Guided Setup", true));
        f.render_widget(loading, area);
        return;
    };

    if area.width >= 84 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(26), Constraint::Min(50)])
            .split(area);

        draw_wizard_sidebar(f, form, cols[0]);
        if form.review_step {
            draw_wizard_review(f, app, form, cols[1]);
        } else {
            draw_form_fields_panel(f, app, form, cols[1], false, true);
        }
    } else {
        let stacked = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(6)])
            .split(area);

        draw_wizard_compact_bar(f, form, stacked[0]);
        if form.review_step {
            draw_wizard_review(f, app, form, stacked[1]);
        } else {
            draw_form_fields_panel(f, app, form, stacked[1], false, true);
        }
    }

    if form.picker.is_some() {
        draw_form_picker_modal(f, form, area);
    }
}

fn draw_wizard_compact_bar(f: &mut Frame, form: &SchemaForm, area: Rect) {
    let total = form.schema.steps.len() + 1;
    let current = if form.review_step {
        total
    } else {
        form.step_idx + 1
    };
    let step_name = if form.review_step {
        "Review & Start".to_string()
    } else {
        form.current_step()
            .map(|s| s.title.clone())
            .unwrap_or_default()
    };

    let pf = &form.schema.preflight;
    let docker_ok = pf.docker_available && pf.docker_compose_available;
    let inner_w = usize::from(area.width.saturating_sub(2));

    let mut spans = vec![
        Span::styled(
            format!(" Step {current}/{total}: "),
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            theme::truncate_str(&step_name, inner_w.saturating_sub(28).max(12)),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  · ", Style::default().fg(theme::MUTED)),
        Span::styled(
            if docker_ok { "Docker ✓" } else { "Docker ✗" },
            Style::default().fg(if docker_ok { theme::OK } else { theme::ERR }),
        ),
    ];

    if inner_w >= 54 {
        let adv = if form.show_advanced {
            " · All fields"
        } else {
            " · 'a' adv"
        };
        spans.push(Span::styled(adv, Style::default().fg(theme::WARN)));
    }

    let bar = Paragraph::new(Line::from(spans)).block(theme::panel("Setup Progress", false));
    f.render_widget(bar, area);
}

fn draw_wizard_sidebar(f: &mut Frame, form: &SchemaForm, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(8), Constraint::Length(9)])
        .split(area);

    let mut items: Vec<ListItem> = form
        .schema
        .steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let active = !form.review_step && i == form.step_idx;
            let done = form.review_step || i < form.step_idx;
            let marker = if active {
                Span::styled(
                    "▶ ",
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                )
            } else if done {
                Span::styled("✓ ", Style::default().fg(theme::OK))
            } else {
                Span::styled("· ", Style::default().fg(theme::MUTED))
            };
            let title_style = if active {
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD)
            } else if done {
                Style::default().fg(theme::SUBTLE)
            } else {
                Style::default().fg(theme::MUTED)
            };
            ListItem::new(Line::from(vec![
                marker,
                Span::styled(
                    theme::truncate_str(&format!("{}. {}", i + 1, step.title), 22),
                    title_style,
                ),
            ]))
        })
        .collect();

    let review_marker = if form.review_step {
        Span::styled(
            "▶ ",
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled("· ", Style::default().fg(theme::MUTED))
    };
    items.push(ListItem::new(Line::from(vec![
        review_marker,
        Span::styled(
            format!("{}. Review & Start", form.schema.steps.len() + 1),
            if form.review_step {
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::MUTED)
            },
        ),
    ])));

    let list = List::new(items).block(theme::panel("Setup Steps", false));
    f.render_widget(list, rows[0]);

    let pf = &form.schema.preflight;
    let docker_span = if pf.docker_available {
        Span::styled("Ready", Style::default().fg(theme::OK))
    } else {
        Span::styled("Unavailable", Style::default().fg(theme::ERR))
    };
    let compose_span = if pf.docker_compose_available {
        Span::styled("Ready", Style::default().fg(theme::OK))
    } else {
        Span::styled("Missing", Style::default().fg(theme::ERR))
    };
    let mode_label = if form.show_advanced {
        "Showing all fields"
    } else {
        "Express ('a' advanced)"
    };
    let preflight_lines = vec![
        Line::from(vec![
            Span::styled("Docker:  ", Style::default().fg(theme::MUTED)),
            docker_span,
        ]),
        Line::from(vec![
            Span::styled("Compose: ", Style::default().fg(theme::MUTED)),
            compose_span,
        ]),
        Line::from(vec![
            Span::styled("GPU:     ", Style::default().fg(theme::MUTED)),
            Span::styled(pf.detected_gpu.clone(), Style::default().fg(theme::ACCENT)),
        ]),
        Line::from(vec![
            Span::styled("TZ:      ", Style::default().fg(theme::MUTED)),
            Span::styled(
                theme::truncate_str(&pf.timezone, 15),
                Style::default().fg(theme::SUBTLE),
            ),
        ]),
        Line::from(vec![
            Span::styled("Disks:   ", Style::default().fg(theme::MUTED)),
            Span::styled(
                format!("{} detected", pf.disks.len()),
                Style::default().fg(theme::SUBTLE),
            ),
        ]),
        Line::from(Span::styled(mode_label, Style::default().fg(theme::WARN))),
    ];
    let preflight = Paragraph::new(preflight_lines)
        .block(theme::panel("System Check", false))
        .wrap(Wrap { trim: true });
    f.render_widget(preflight, rows[1]);
}

pub fn draw_form_fields_panel(
    f: &mut Frame,
    app: &App,
    form: &SchemaForm,
    area: Rect,
    settings_mode: bool,
    focused: bool,
) {
    let Some(step) = form.current_step() else {
        return;
    };
    let visible = form.visible_fields();

    let mut title = if settings_mode {
        step.title.clone()
    } else {
        format!(
            "Step {}/{}: {}",
            form.step_idx + 1,
            form.schema.steps.len(),
            step.title
        )
    };
    if let Some(busy) = app.visible_busy_label() {
        title.push_str(&format!("  {} {busy}", theme::spinner(app.tick)));
    }

    let block = theme::panel(title, focused);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let inner_w = usize::from(inner.width.max(1));
    let desc_lines = if step.description.trim().is_empty() {
        0u16
    } else {
        (step.description.chars().count().div_ceil(inner_w) as u16).clamp(1, 3)
    };
    let has_banner = form.banner.is_some();
    let details_h = if inner.height >= 17 {
        5
    } else if inner.height >= 12 {
        4
    } else if inner.height >= 9 {
        3
    } else {
        0
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(desc_lines),
            Constraint::Length(if has_banner { 2 } else { 0 }),
            Constraint::Min(4),
            Constraint::Length(details_h),
        ])
        .split(inner);

    if desc_lines > 0 {
        let desc = Paragraph::new(step.description.as_str())
            .style(Style::default().fg(theme::SUBTLE))
            .wrap(Wrap { trim: true });
        f.render_widget(desc, chunks[0]);
    }

    if let Some((msg, ok)) = &form.banner {
        let color = if *ok { theme::OK } else { theme::ERR };
        let p = Paragraph::new(format!(" {msg}"))
            .style(Style::default().fg(color).add_modifier(Modifier::BOLD))
            .wrap(Wrap { trim: true });
        f.render_widget(p, chunks[1]);
    }

    // Use a single-row key/value layout when wide enough, and switch cleanly to
    // a stacked 2-line layout on narrow terminals so field values are never cut off.
    let single_line = inner_w >= 58;
    let label_w = if single_line {
        (inner_w * 42 / 100).clamp(18, 30)
    } else {
        inner_w.saturating_sub(2)
    };
    let val_w = if single_line {
        inner_w.saturating_sub(label_w + 3).max(10)
    } else {
        inner_w.saturating_sub(4).max(10)
    };

    let mut items = Vec::with_capacity(visible.len());
    for (idx, field) in visible.iter().enumerate() {
        let selected = focused && idx == form.field_idx;
        let is_editing = selected && form.editing_text;
        let readonly = form.is_field_readonly(field);
        let err = form.field_errors.get(&field.id);

        let val_text = if is_editing {
            let masked = field.field_type == FieldType::Password && !form.reveal_secret;
            form.text_input.render_with_cursor_window(masked, val_w)
        } else {
            theme::truncate_str(&form.display_value(field), val_w)
        };

        let label_color = if err.is_some() {
            theme::ERR
        } else if readonly {
            theme::MUTED
        } else if selected {
            theme::ACCENT_ALT
        } else {
            theme::TEXT
        };

        let val_color = if is_editing {
            theme::WARN
        } else if readonly {
            theme::MUTED
        } else if field.field_type == FieldType::Toggle {
            if form.answers.get_bool(&field.id).unwrap_or(false) {
                theme::OK
            } else {
                theme::MUTED
            }
        } else {
            theme::TEXT
        };

        let req_tag = if readonly {
            " [locked]"
        } else if field.required {
            " *"
        } else {
            ""
        };
        let label_raw = format!("{}{}", field.label, req_tag);
        let label_style = Style::default().fg(label_color).add_modifier(if selected {
            Modifier::BOLD
        } else {
            Modifier::empty()
        });

        let mut lines = if single_line {
            let fitted_label = theme::truncate_str(&label_raw, label_w);
            vec![Line::from(vec![
                Span::styled(
                    if selected { "▸ " } else { "  " },
                    Style::default().fg(theme::ACCENT),
                ),
                Span::styled(
                    format!("{:<width$} ", fitted_label, width = label_w),
                    label_style,
                ),
                Span::styled(val_text, Style::default().fg(val_color)),
            ])]
        } else {
            vec![
                Line::from(vec![
                    Span::styled(
                        if selected { "▸ " } else { "  " },
                        Style::default().fg(theme::ACCENT),
                    ),
                    Span::styled(theme::truncate_str(&label_raw, label_w), label_style),
                ]),
                Line::from(vec![
                    Span::styled("    ", Style::default()),
                    Span::styled(val_text, Style::default().fg(val_color)),
                ]),
            ]
        };

        if let Some(err_msg) = err {
            lines.push(Line::from(Span::styled(
                theme::truncate_str(&format!("    ✗ {err_msg}"), inner_w),
                Style::default().fg(theme::ERR),
            )));
        }

        let item = ListItem::new(lines);
        items.push(if selected {
            item.style(Style::default().bg(theme::SURFACE_HL))
        } else {
            item
        });
    }

    let mut list_state = ListState::default();
    if !visible.is_empty() && focused {
        list_state.select(Some(form.field_idx));
    }
    let list = List::new(items);
    f.render_stateful_widget(list, chunks[2], &mut list_state);

    if details_h == 0 {
        return;
    }

    // Bottom contextual help for focused field
    let mut help_lines = Vec::new();
    if !focused {
        help_lines.push(Line::from(Span::styled(
            "Press →, l, Enter, or Tab to edit settings in this category.",
            Style::default().fg(theme::SUBTLE),
        )));
    } else if let Some(field) = form.selected_field() {
        if let Some(desc) = &field.description {
            if details_h >= 4 {
                help_lines.push(Line::from(Span::styled(
                    desc.clone(),
                    Style::default().fg(theme::SUBTLE),
                )));
            }
        }
        let tip = if form.is_field_readonly(field) {
            "Locked after initial setup"
        } else {
            match field.field_type {
                FieldType::Toggle => "Space or Enter: toggle on/off",
                FieldType::Select => "Space or Enter: choose option",
                FieldType::MultiSelect => "Space or Enter: open checklist",
                FieldType::Password => {
                    if form.editing_text {
                        "Enter: save · Esc: cancel · Ctrl+R: reveal"
                    } else {
                        "Space/Enter: edit · Ctrl+R: reveal/mask"
                    }
                }
                FieldType::Path => {
                    if form.can_pick_disk() {
                        "Space/Enter: edit path · d: pick disk"
                    } else {
                        "Space or Enter: edit path"
                    }
                }
                FieldType::Text => {
                    if form.editing_text {
                        "Enter: save · Esc: cancel · Ctrl+U: clear"
                    } else {
                        "Space or Enter: edit value"
                    }
                }
            }
        };
        help_lines.push(Line::from(Span::styled(
            tip,
            Style::default().fg(theme::ACCENT),
        )));
    }
    let help = Paragraph::new(help_lines)
        .block(theme::panel("Details", false))
        .wrap(Wrap { trim: true });
    f.render_widget(help, chunks[3]);
}

fn draw_wizard_review(f: &mut Frame, app: &App, form: &SchemaForm, area: Rect) {
    let block = theme::panel("Review & Start", true);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(4), Constraint::Length(2)])
        .split(inner);

    let intro = Paragraph::new(
        "Review your settings below. Press Enter to save config, start services, and connect everything.",
    )
    .style(Style::default().fg(theme::SUBTLE))
    .wrap(Wrap { trim: true });
    f.render_widget(intro, chunks[0]);

    let tbl_w = usize::from(chunks[1].width);
    let wide = tbl_w >= 66;
    let summary = form.summary_rows();

    let (header, widths, rows): (Row, Vec<Constraint>, Vec<Row>) = if wide {
        let val_w = tbl_w.saturating_sub(16 + 24 + 2).max(16);
        let rows = summary
            .iter()
            .map(|(step, field, value)| {
                Row::new(vec![
                    Span::styled(
                        theme::truncate_str(step, 16),
                        Style::default().fg(theme::MUTED),
                    ),
                    Span::styled(
                        theme::truncate_str(field, 24),
                        Style::default().fg(theme::TEXT),
                    ),
                    Span::styled(
                        theme::truncate_str(value, val_w),
                        Style::default().fg(theme::ACCENT_ALT),
                    ),
                ])
            })
            .collect();
        (
            Row::new(vec!["Section", "Setting", "Value"]),
            vec![
                Constraint::Length(16),
                Constraint::Length(24),
                Constraint::Min(16),
            ],
            rows,
        )
    } else {
        let field_w = (tbl_w * 46 / 100).max(14);
        let val_w = tbl_w.saturating_sub(field_w + 1).max(12);
        let rows = summary
            .iter()
            .map(|(_, field, value)| {
                Row::new(vec![
                    Span::styled(
                        theme::truncate_str(field, field_w),
                        Style::default().fg(theme::TEXT),
                    ),
                    Span::styled(
                        theme::truncate_str(value, val_w),
                        Style::default().fg(theme::ACCENT_ALT),
                    ),
                ])
            })
            .collect();
        (
            Row::new(vec!["Setting", "Value"]),
            vec![Constraint::Length(field_w as u16), Constraint::Min(12)],
            rows,
        )
    };

    let mut table_state = TableState::default();
    if !rows.is_empty() {
        table_state.select(Some(form.review_selected.min(rows.len() - 1)));
    }

    let table = Table::new(rows, widths)
        .header(
            header.style(
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
        )
        .row_highlight_style(theme::highlight_style());
    f.render_stateful_widget(table, chunks[1], &mut table_state);

    let footer = if let Some(busy) = app.visible_busy_label() {
        Paragraph::new(format!(" {} {busy}", theme::spinner(app.tick))).style(
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        )
    } else if let Some((msg, ok)) = &form.banner {
        Paragraph::new(format!(" {msg}")).style(Style::default().fg(if *ok {
            theme::OK
        } else {
            theme::ERR
        }))
    } else {
        Paragraph::new(" Press Enter to start, or ↑/↓ to scroll.")
            .style(Style::default().fg(theme::MUTED))
    };
    f.render_widget(footer, chunks[2]);
}

pub fn draw_form_picker_modal(f: &mut Frame, form: &SchemaForm, area: Rect) {
    let Some((kind, selected_idx)) = &form.picker else {
        return;
    };
    let modal_area = theme::modal_rect(66, 20, area);
    f.render_widget(Clear, modal_area);
    let inner_w = usize::from(modal_area.width.saturating_sub(2)).max(12);

    let (title, items): (String, Vec<ListItem>) = match kind {
        PickerKind::DiskPicker => {
            let mount_w = inner_w.saturating_sub(24).clamp(10, 24);
            let items = form
                .schema
                .preflight
                .disks
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let sel = i == *selected_idx;
                    let text = format!(
                        "{} {:<mw$} {} free / {} ({})",
                        if sel { "▸" } else { " " },
                        theme::truncate_str(&d.mount_point, mount_w),
                        theme::format_bytes(d.available_bytes),
                        theme::format_bytes(d.total_bytes),
                        d.filesystem,
                        mw = mount_w,
                    );
                    let item = ListItem::new(theme::truncate_str(&text, inner_w));
                    if sel {
                        item.style(theme::highlight_style())
                    } else {
                        item.style(Style::default().fg(theme::TEXT))
                    }
                })
                .collect();
            ("Choose Mounted Disk".to_string(), items)
        }
        PickerKind::Select => {
            let field = form.selected_field();
            let title = field
                .map(|f| format!("Choose {}", f.label))
                .unwrap_or_else(|| "Choose Option".to_string());
            let cur = field
                .and_then(|f| form.answers.get_str(&f.id))
                .unwrap_or("");
            let items = field
                .map(|f| {
                    f.options
                        .iter()
                        .enumerate()
                        .map(|(i, o)| {
                            let sel = i == *selected_idx;
                            let check = if o.value == cur { "●" } else { "○" };
                            let mut lines = vec![Line::from(vec![
                                Span::styled(
                                    format!(" {} {check} ", if sel { "▸" } else { " " }),
                                    Style::default().fg(theme::ACCENT),
                                ),
                                Span::styled(
                                    theme::truncate_str(&o.label, inner_w.saturating_sub(6)),
                                    Style::default().fg(theme::TEXT).add_modifier(if sel {
                                        Modifier::BOLD
                                    } else {
                                        Modifier::empty()
                                    }),
                                ),
                            ])];
                            if let Some(desc) = &o.description {
                                lines.push(Line::from(Span::styled(
                                    format!(
                                        "       {}",
                                        theme::truncate_str(desc, inner_w.saturating_sub(7))
                                    ),
                                    Style::default().fg(theme::SUBTLE),
                                )));
                            }
                            let item = ListItem::new(lines);
                            if sel {
                                item.style(Style::default().bg(theme::SURFACE_HL))
                            } else {
                                item
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            (title, items)
        }
        PickerKind::MultiSelect => {
            let field = form.selected_field();
            let title = field
                .map(|f| {
                    if inner_w >= 46 {
                        format!("{} (Space toggle, Enter done)", f.label)
                    } else {
                        f.label.clone()
                    }
                })
                .unwrap_or_else(|| "Multi-Select".to_string());
            let chosen = field
                .and_then(|f| form.answers.get_str_list(&f.id))
                .unwrap_or_default();
            let items = field
                .map(|f| {
                    f.options
                        .iter()
                        .enumerate()
                        .map(|(i, o)| {
                            let sel = i == *selected_idx;
                            let checked = chosen.iter().any(|v| v == &o.value);
                            let box_str = if checked { "[x]" } else { "[ ]" };
                            let item = ListItem::new(Line::from(vec![
                                Span::styled(
                                    format!(" {} ", if sel { "▸" } else { " " }),
                                    Style::default().fg(theme::ACCENT),
                                ),
                                Span::styled(
                                    format!("{box_str} "),
                                    Style::default().fg(if checked {
                                        theme::OK
                                    } else {
                                        theme::MUTED
                                    }),
                                ),
                                Span::styled(
                                    theme::truncate_str(&o.label, inner_w.saturating_sub(8)),
                                    Style::default().fg(theme::TEXT),
                                ),
                            ]));
                            if sel {
                                item.style(Style::default().bg(theme::SURFACE_HL))
                            } else {
                                item
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            (title, items)
        }
    };

    let mut state = ListState::default();
    state.select(Some(*selected_idx));
    let list = List::new(items).block(theme::modal_block(title, theme::ACCENT));
    f.render_stateful_widget(list, modal_area, &mut state);
}

pub fn draw_apply_progress(f: &mut Frame, app: &App, progress: &ApplyProgressState, area: Rect) {
    let block = theme::panel("Applying Configuration", true);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(if progress.warnings.is_empty() && progress.error.is_none() {
                2
            } else {
                5
            }),
        ])
        .split(inner);

    let pct = progress.progress_percent.min(100);
    let gauge_color = if progress.error.is_some() {
        theme::ERR
    } else if progress.done {
        theme::OK
    } else {
        theme::ACCENT
    };
    let gauge = Gauge::default()
        .block(theme::panel("Progress", false))
        .gauge_style(Style::default().fg(gauge_color).bg(Color::DarkGray))
        .percent(u16::from(pct))
        .label(format!("{pct}%"));
    f.render_widget(gauge, chunks[0]);

    let status_prefix = if progress.done {
        "✓"
    } else if progress.error.is_some() {
        "✗"
    } else {
        theme::spinner(app.tick)
    };
    let msg = Paragraph::new(format!(" {status_prefix} {}", progress.message))
        .style(
            Style::default()
                .fg(if progress.error.is_some() {
                    theme::ERR
                } else if progress.done {
                    theme::OK
                } else {
                    theme::TEXT
                })
                .add_modifier(Modifier::BOLD),
        )
        .wrap(Wrap { trim: true });
    f.render_widget(msg, chunks[1]);

    let tbl_inner_w = usize::from(chunks[2].width.saturating_sub(2));
    let svc_w = if tbl_inner_w >= 54 { 16 } else { 13 };
    let st_w = if tbl_inner_w >= 54 { 13 } else { 11 };
    let det_w = tbl_inner_w.saturating_sub(svc_w + st_w + 2).max(10);

    let rows: Vec<Row> = progress
        .services
        .iter()
        .map(|(svc, (st, detail))| {
            let ready = st == "ready" || st == "healthy";
            let (icon, color) = theme::state_badge(st, ready);
            Row::new(vec![
                Span::styled(
                    theme::truncate_str(&format!(" {icon} {svc}"), svc_w),
                    Style::default().fg(color),
                ),
                Span::styled(
                    theme::truncate_str(theme::human_state_label(st, ready), st_w),
                    Style::default().fg(color),
                ),
                Span::styled(
                    detail
                        .as_deref()
                        .map(|d| theme::truncate_str(d, det_w))
                        .unwrap_or_default(),
                    Style::default().fg(theme::SUBTLE),
                ),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(svc_w as u16),
            Constraint::Length(st_w as u16),
            Constraint::Min(10),
        ],
    )
    .header(
        Row::new(vec![" Service", "Status", "Details"]).style(
            Style::default()
                .fg(theme::ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
    )
    .block(theme::panel("Services", false));
    f.render_widget(table, chunks[2]);

    if let Some(err) = &progress.error {
        let p = Paragraph::new(format!("Couldn't finish: {err}"))
            .style(Style::default().fg(theme::ERR))
            .block(theme::panel("Setup Error", false))
            .wrap(Wrap { trim: true });
        f.render_widget(p, chunks[3]);
    } else if !progress.warnings.is_empty() {
        let lines: Vec<Line> = progress
            .warnings
            .iter()
            .map(|w| {
                Line::from(Span::styled(
                    format!(" • {w}"),
                    Style::default().fg(theme::WARN),
                ))
            })
            .collect();
        let p = Paragraph::new(lines)
            .block(theme::panel("Warnings (Enter or Esc to continue)", false))
            .wrap(Wrap { trim: true });
        f.render_widget(p, chunks[3]);
    } else if progress.done {
        let p = Paragraph::new(theme::fit_hint_line(
            &[("Enter/Esc", "Open Dashboard")],
            chunks[3].width,
        ));
        f.render_widget(p, chunks[3]);
    } else {
        let p = Paragraph::new(" Waiting for services to finish configuring…")
            .style(Style::default().fg(theme::MUTED));
        f.render_widget(p, chunks[3]);
    }
}

pub fn draw_recovery_modal(f: &mut Frame, app: &App, area: Rect) {
    let Some(rec) = &app.setup_recovery else {
        return;
    };
    let modal = theme::modal_rect(62, 14, area);
    f.render_widget(Clear, modal);

    let block = theme::modal_block("Unfinished Setup", theme::WARN);
    let inner = block.inner(modal);
    f.render_widget(block, modal);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(5), Constraint::Length(1)])
        .split(inner);

    let completed = if rec.completed.is_empty() {
        "none yet".to_string()
    } else {
        rec.completed.join(", ")
    };
    let remaining = if rec.remaining.is_empty() {
        "final steps".to_string()
    } else {
        rec.remaining.join(", ")
    };

    let lines = vec![
        Line::from(Span::styled(
            "A previous setup or settings change stopped partway through.",
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("Completed: ", Style::default().fg(theme::OK)),
            Span::styled(completed, Style::default().fg(theme::SUBTLE)),
        ]),
        Line::from(vec![
            Span::styled("Remaining: ", Style::default().fg(theme::WARN)),
            Span::styled(remaining, Style::default().fg(theme::TEXT)),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Resume to pick up where it stopped, or edit your settings first.",
            Style::default().fg(theme::SUBTLE),
        )),
    ];

    let p = Paragraph::new(lines).wrap(Wrap { trim: true });
    f.render_widget(p, chunks[0]);

    let footer = theme::fit_hint_line(
        &[("r", "Resume"), ("e", "Edit Settings"), ("Esc", "Dismiss")],
        chunks[1].width,
    );
    f.render_widget(Paragraph::new(footer), chunks[1]);
}
