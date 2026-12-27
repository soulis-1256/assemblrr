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

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(28), Constraint::Min(46)])
        .split(area);

    draw_wizard_sidebar(f, form, cols[0]);
    if form.review_step {
        draw_wizard_review(f, app, form, cols[1]);
    } else {
        draw_form_fields_panel(f, app, form, cols[1], false, true);
    }

    if form.picker.is_some() {
        draw_form_picker_modal(f, form, area);
    }
}

fn draw_wizard_sidebar(f: &mut Frame, form: &SchemaForm, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(10), Constraint::Length(9)])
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
                Span::styled(format!("{}. {}", i + 1, step.title), title_style),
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
        "Express ('a' for advanced)"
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
            Span::styled(pf.timezone.clone(), Style::default().fg(theme::SUBTLE)),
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

    let has_banner = form.banner.is_some();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(if has_banner { 2 } else { 0 }),
            Constraint::Min(6),
            Constraint::Length(4),
        ])
        .split(inner);

    let desc = Paragraph::new(step.description.as_str())
        .style(Style::default().fg(theme::SUBTLE))
        .wrap(Wrap { trim: true });
    f.render_widget(desc, chunks[0]);

    if let Some((msg, ok)) = &form.banner {
        let color = if *ok { theme::OK } else { theme::ERR };
        let p = Paragraph::new(format!(" {msg}"))
            .style(Style::default().fg(color).add_modifier(Modifier::BOLD));
        f.render_widget(p, chunks[1]);
    }

    let mut items = Vec::with_capacity(visible.len());
    for (idx, field) in visible.iter().enumerate() {
        let selected = focused && idx == form.field_idx;
        let is_editing = selected && form.editing_text;
        let readonly = form.is_field_readonly(field);
        let err = form.field_errors.get(&field.id);

        let val_text = if is_editing {
            let masked = field.field_type == FieldType::Password && !form.reveal_secret;
            form.text_input.render_with_cursor(masked)
        } else {
            form.display_value(field)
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

        let mut lines = vec![Line::from(vec![
            Span::styled(
                if selected { "▸ " } else { "  " },
                Style::default().fg(theme::ACCENT),
            ),
            Span::styled(
                format!("{:<32}", format!("{}{}", field.label, req_tag)),
                Style::default().fg(label_color).add_modifier(if selected {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ),
            Span::styled(val_text, Style::default().fg(val_color)),
        ])];

        if let Some(err_msg) = err {
            lines.push(Line::from(Span::styled(
                format!("    ✗ {err_msg}"),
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

    // Bottom contextual help for focused field
    let mut help_lines = Vec::new();
    if !focused {
        help_lines.push(Line::from(Span::styled(
            "Press →, l, Enter, or Tab to edit settings in this category.",
            Style::default().fg(theme::SUBTLE),
        )));
    } else if let Some(field) = form.selected_field() {
        if let Some(desc) = &field.description {
            help_lines.push(Line::from(Span::styled(
                desc.clone(),
                Style::default().fg(theme::SUBTLE),
            )));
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
                        "Enter: save  ·  Esc: cancel  ·  Ctrl+R: reveal/mask"
                    } else {
                        "Space or Enter: edit password  ·  Ctrl+R: reveal/mask"
                    }
                }
                FieldType::Path => {
                    if form.can_pick_disk() {
                        "Space or Enter: edit path  ·  d: pick mounted disk"
                    } else {
                        "Space or Enter: edit path"
                    }
                }
                FieldType::Text => {
                    if form.editing_text {
                        "Enter: save  ·  Esc: cancel  ·  ←/→: move cursor  ·  Ctrl+U: clear"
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
        .constraints([Constraint::Length(2), Constraint::Min(6), Constraint::Length(2)])
        .split(inner);

    let intro = Paragraph::new(
        "Review your settings below. Press Enter to save config, start services, and connect everything.",
    )
    .style(Style::default().fg(theme::SUBTLE))
    .wrap(Wrap { trim: true });
    f.render_widget(intro, chunks[0]);

    let summary = form.summary_rows();
    let rows: Vec<Row> = summary
        .iter()
        .map(|(step, field, value)| {
            Row::new(vec![
                Span::styled(step.clone(), Style::default().fg(theme::MUTED)),
                Span::styled(field.clone(), Style::default().fg(theme::TEXT)),
                Span::styled(value.clone(), Style::default().fg(theme::ACCENT_ALT)),
            ])
        })
        .collect();

    let mut table_state = TableState::default();
    if !rows.is_empty() {
        table_state.select(Some(form.review_selected.min(rows.len() - 1)));
    }

    let table = Table::new(
        rows,
        [
            Constraint::Length(18),
            Constraint::Length(28),
            Constraint::Min(20),
        ],
    )
    .header(
        Row::new(vec!["Section", "Setting", "Value"]).style(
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
    let modal_area = theme::centered_rect(64, 62, area);
    f.render_widget(Clear, modal_area);

    let (title, items): (String, Vec<ListItem>) = match kind {
        PickerKind::DiskPicker => {
            let items = form
                .schema
                .preflight
                .disks
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let sel = i == *selected_idx;
                    let text = format!(
                        "{} {:<24} {} free / {} ({})",
                        if sel { "▸" } else { " " },
                        d.mount_point,
                        theme::format_bytes(d.available_bytes),
                        theme::format_bytes(d.total_bytes),
                        d.filesystem
                    );
                    let item = ListItem::new(text);
                    if sel {
                        item.style(theme::highlight_style())
                    } else {
                        item.style(Style::default().fg(theme::TEXT))
                    }
                })
                .collect();
            ("Choose Mounted Disk for Media Library".to_string(), items)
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
                                    o.label.clone(),
                                    Style::default().fg(theme::TEXT).add_modifier(if sel {
                                        Modifier::BOLD
                                    } else {
                                        Modifier::empty()
                                    }),
                                ),
                            ])];
                            if let Some(desc) = &o.description {
                                lines.push(Line::from(Span::styled(
                                    format!("       {desc}"),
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
                .map(|f| format!("{} (Space to toggle, Enter when done)", f.label))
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
                                Span::styled(o.label.clone(), Style::default().fg(theme::TEXT)),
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
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(if progress.warnings.is_empty() && progress.error.is_none() {
                2
            } else {
                6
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

    let rows: Vec<Row> = progress
        .services
        .iter()
        .map(|(svc, (st, detail))| {
            let ready = st == "ready" || st == "healthy";
            let (icon, color) = theme::state_badge(st, ready);
            Row::new(vec![
                Span::styled(format!(" {icon} {svc}"), Style::default().fg(color)),
                Span::styled(
                    theme::human_state_label(st, ready),
                    Style::default().fg(color),
                ),
                Span::styled(
                    detail.clone().unwrap_or_default(),
                    Style::default().fg(theme::SUBTLE),
                ),
            ])
        })
        .collect();
    let table = Table::new(
        rows,
        [
            Constraint::Length(18),
            Constraint::Length(15),
            Constraint::Min(24),
        ],
    )
    .header(
        Row::new(vec!["Service", "Status", "Details"]).style(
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
        let p = Paragraph::new(theme::hint_line(&[("Enter / Esc", "Open Dashboard")]));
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
    let modal = theme::centered_rect(64, 52, area);
    f.render_widget(Clear, modal);

    let block = theme::modal_block("Unfinished Setup", theme::WARN);
    let inner = block.inner(modal);
    f.render_widget(block, modal);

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
        Line::from(""),
        theme::hint_line(&[
            ("r", "Resume"),
            ("e", "Edit Settings"),
            ("Esc", "Dismiss"),
        ]),
    ];

    let p = Paragraph::new(lines).wrap(Wrap { trim: true });
    f.render_widget(p, inner);
}
