pub mod activity;
pub mod settings;
pub mod setup;
pub mod sources;
pub mod stack;
pub mod system;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};
use ratatui::Frame;

use crate::tui::app::{ActivityPane, App, ConfirmAction, Mode, SourcesKind, Tab, ToastLevel};
use crate::tui::form::{PickerKind, SchemaForm};
use crate::tui::theme;

pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(if app.toast.is_some() { 1 } else { 0 }),
            Constraint::Length(1),
        ])
        .split(area);

    draw_header(f, app, chunks[0]);

    match &app.mode {
        Mode::SetupWizard => setup::draw_setup_wizard(f, app, chunks[1]),
        Mode::ApplyProgress(progress) => setup::draw_apply_progress(f, app, progress, chunks[1]),
        Mode::Dashboard => match app.tab {
            Tab::Stack => stack::draw_stack_tab(f, app, chunks[1]),
            Tab::Settings => settings::draw_settings_tab(f, app, chunks[1]),
            Tab::Sources => sources::draw_sources_tab(f, app, chunks[1]),
            Tab::Activity => activity::draw_activity_tab(f, app, chunks[1]),
            Tab::Daemon => system::draw_daemon_tab(f, app, chunks[1]),
        },
    }

    if let Some(toast) = &app.toast {
        let color = match toast.level {
            ToastLevel::Info => theme::OK,
            ToastLevel::Warn => theme::WARN,
            ToastLevel::Error => theme::ERR,
        };
        let p = Paragraph::new(format!(" {}", toast.message))
            .style(Style::default().fg(color).add_modifier(Modifier::BOLD));
        f.render_widget(p, chunks[2]);
    }

    draw_footer(f, app, chunks[3]);

    if app.show_recovery_modal && app.setup_recovery.is_some() {
        setup::draw_recovery_modal(f, app, area);
    }
    if let Some(confirm) = &app.confirm_modal {
        draw_confirm_modal(f, confirm, area);
    }
    if app.show_help {
        draw_help_modal(f, area);
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let brand_width = if area.width < 88 { 14 } else { 22 };
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(brand_width), Constraint::Min(40)])
        .split(area);

    let brand_spans = if area.width < 88 {
        vec![Span::styled(
            " assemblrr",
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )]
    } else {
        vec![
            Span::styled(
                " assemblrr",
                Style::default()
                    .fg(theme::ACCENT_ALT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" v{}", env!("CARGO_PKG_VERSION")),
                Style::default().fg(theme::MUTED),
            ),
        ]
    };
    let brand = Paragraph::new(Line::from(brand_spans)).block(theme::panel("Console", false));
    f.render_widget(brand, cols[0]);

    if matches!(app.mode, Mode::Dashboard) {
        let block = theme::panel("Navigation", false);
        let inner = block.inner(cols[1]);
        f.render_widget(block, cols[1]);

        let daemon_dot = if app.ws_connected { "●" } else { "◐" };
        let daemon_dot_color = if app.ws_connected {
            theme::OK
        } else {
            theme::WARN
        };
        let compact = inner.width < 76;
        let daemon_width = if compact { 12 } else { 14 };
        let nav_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(28), Constraint::Length(daemon_width)])
            .split(inner);

        let left_tabs = [Tab::Stack, Tab::Settings, Tab::Sources, Tab::Activity];
        let mut left_spans = Vec::new();
        for (i, t) in left_tabs.iter().enumerate() {
            if i > 0 {
                left_spans.push(Span::styled("│", Style::default().fg(theme::MUTED)));
            }
            let selected = *t == app.tab;
            let dirty_mark = match t {
                Tab::Settings if app.settings_form.as_ref().is_some_and(|f| f.is_dirty()) => "*",
                Tab::Sources if app.sources.has_any_dirty() => "*",
                _ => "",
            };
            let style = if selected {
                Style::default()
                    .fg(theme::ACCENT_ALT)
                    .bg(theme::SURFACE_HL)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::SUBTLE)
            };
            left_spans.push(Span::styled(
                if compact {
                    format!("{}:{}{dirty_mark}", i + 1, t.label())
                } else {
                    format!(" {}:{}{dirty_mark} ", i + 1, t.label())
                },
                style,
            ));
        }
        left_spans.push(Span::styled("│", Style::default().fg(theme::MUTED)));
        left_spans.push(Span::styled(
            if compact {
                "w:Setup"
            } else {
                " w:Setup Wizard"
            },
            Style::default().fg(theme::ACCENT),
        ));
        f.render_widget(Paragraph::new(Line::from(left_spans)), nav_cols[0]);

        let daemon_selected = app.tab == Tab::Daemon;
        let daemon_style = if daemon_selected {
            Style::default()
                .fg(theme::ACCENT_ALT)
                .bg(theme::SURFACE_HL)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::SUBTLE)
        };
        let daemon_dot_style = if daemon_selected {
            Style::default()
                .fg(daemon_dot_color)
                .bg(theme::SURFACE_HL)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(daemon_dot_color)
        };
        let daemon_pill = Paragraph::new(Line::from(vec![
            Span::styled(" 5:Daemon ", daemon_style),
            Span::styled(format!("{daemon_dot} "), daemon_dot_style),
        ]));
        f.render_widget(daemon_pill, nav_cols[1]);
    } else {
        let (dot, dot_color) = if app.ws_connected {
            ("●", theme::OK)
        } else {
            ("◐", theme::WARN)
        };
        let mode_title = match app.mode {
            Mode::SetupWizard => "Guided Setup",
            Mode::ApplyProgress(_) => "Applying Configuration",
            Mode::Dashboard => "",
        };
        let p = Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {mode_title}   "),
                Style::default()
                    .fg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(dot, Style::default().fg(dot_color)),
            Span::styled(
                if app.ws_connected {
                    " daemon live"
                } else {
                    " connecting"
                },
                Style::default().fg(dot_color),
            ),
        ]))
        .block(theme::panel("Setup", false));
        f.render_widget(p, cols[1]);
    }
}

fn picker_hints(form: &SchemaForm) -> Line<'static> {
    if matches!(form.picker, Some((PickerKind::MultiSelect, _))) {
        theme::hint_line(&[("↑↓", "Move"), ("Space", "Toggle"), ("Enter/Esc", "Close")])
    } else {
        theme::hint_line(&[
            ("↑↓/jk", "Move"),
            ("Space/Enter", "Select"),
            ("Esc", "Close"),
        ])
    }
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let mut hints = match &app.mode {
        Mode::SetupWizard => {
            let exit = if app.health.as_ref().is_some_and(|h| h.installed) {
                "Exit"
            } else {
                "Quit"
            };
            if let Some(form) = &app.wizard_form {
                if form.editing_text {
                    theme::hint_line(&[
                        ("Enter", "Save"),
                        ("Esc", "Cancel"),
                        ("←/→", "Cursor"),
                        ("Ctrl+U", "Clear"),
                        ("Ctrl+R", "Reveal"),
                    ])
                } else if form.picker.is_some() {
                    picker_hints(form)
                } else if form.review_step {
                    theme::hint_line(&[
                        ("Enter", "Start Setup"),
                        ("↑↓", "Scroll"),
                        ("Shift+Tab", "Back"),
                        ("Esc", exit),
                        ("q", "Quit"),
                    ])
                } else {
                    let mut pairs = vec![
                        ("Tab", "Next"),
                        ("Shift+Tab", "Back"),
                        ("Esc", exit),
                        ("↑↓", "Field"),
                        ("Enter", "Edit"),
                    ];
                    if form.can_pick_disk() {
                        pairs.push(("d", "Disks"));
                    }
                    pairs.push(("?", "Help"));
                    theme::hint_line(&pairs)
                }
            } else {
                theme::hint_line(&[("R", "Retry"), ("Esc", exit), ("q", "Quit")])
            }
        }
        Mode::ApplyProgress(p) => {
            let mut pairs = vec![];
            if p.done || p.error.is_some() {
                pairs.push(("Enter/Esc", "Continue"));
            }
            if p.error.is_some() {
                if app.setup_recovery.is_some() {
                    pairs.push(("r", "Resume"));
                }
                pairs.push(("e", "Edit Settings"));
            }
            pairs.push(("q", "Quit"));
            theme::hint_line(&pairs)
        }
        Mode::Dashboard => dashboard_footer_line(app),
    };
    // Keep the key and label visible together on narrow terminals.
    if hints.width() > usize::from(area.width) {
        for label in hints.spans.iter_mut().skip(1).step_by(2) {
            label.content = format!("{} ", label.content.trim()).into();
        }
    }
    f.render_widget(Paragraph::new(hints), area);
}

fn dashboard_footer_line(app: &App) -> Line<'static> {
    match app.tab {
        Tab::Stack => {
            if app.logs_view.is_some() {
                return theme::hint_line(&[
                    ("↑↓/jk", "Scroll"),
                    ("PgUp/PgDn", "Page"),
                    ("g/G", "Top/Bottom"),
                    ("t", "Lines"),
                    ("R", "Refresh"),
                    ("Esc", "Close"),
                ]);
            }
            let mut pairs = Vec::new();
            if !app.stack_busy && !app.stack_all_ready() {
                pairs.push(("s", "Start"));
            }
            if !app.stack_busy && app.stack_any_active() {
                pairs.push(("x", "Stop"));
                pairs.push(("r", "Restart"));
            }
            pairs.push(("o", "Open"));
            pairs.push(("Enter", "Logs"));
            pairs.push(("R", "Refresh"));
            pairs.push(("?", "Help"));
            pairs.push(("q", "Quit"));
            theme::hint_line(&pairs)
        }
        Tab::Settings => {
            if let Some(form) = &app.settings_form {
                if form.editing_text {
                    return theme::hint_line(&[
                        ("Enter", "Save"),
                        ("Esc", "Cancel"),
                        ("←/→", "Cursor"),
                        ("Ctrl+U", "Clear"),
                        ("Ctrl+R", "Reveal"),
                    ]);
                }
                if form.picker.is_some() {
                    return picker_hints(form);
                }
                let mut pairs: Vec<(&'static str, &'static str)> = vec![
                    ("←→/hl/Tab", "Pane"),
                    ("↑↓/jk", "Move"),
                    ("Space/Enter", if app.settings_focus_sidebar { "Open" } else { "Edit" }),
                ];
                if !app.settings_focus_sidebar && form.can_pick_disk() {
                    pairs.push(("d", "Disks"));
                }
                if form.is_dirty() || form.replace_id.is_some() {
                    pairs.push(("Ctrl+S", "Apply"));
                    if form.is_dirty() {
                        pairs.push(("D", "Discard"));
                    }
                }
                pairs.push(("?", "Help"));
                pairs.push(("q", "Quit"));
                theme::hint_line(&pairs)
            } else {
                theme::hint_line(&[("1-5", "Tabs"), ("?", "Help"), ("q", "Quit")])
            }
        }
        Tab::Sources => {
            if app.sources.searching {
                return theme::hint_line(&[
                    ("Enter", "Search"),
                    ("Esc", "Cancel"),
                    ("←/→", "Cursor"),
                    ("Ctrl+U", "Clear"),
                ]);
            }
            if !app.sources.active_ready() {
                let mut pairs: Vec<(&'static str, &'static str)> =
                    vec![("←→/hl/Tab", "Sub-tab")];
                if !app.stack_busy && !app.stack_all_ready() {
                    pairs.push(("s", "Start Services"));
                }
                pairs.push(("R", "Retry"));
                pairs.push(("1-5", "Tabs"));
                pairs.push(("q", "Quit"));
                return theme::hint_line(&pairs);
            }
            let mut pairs: Vec<(&'static str, &'static str)> = vec![
                ("←→/hl/Tab", "Sub-tab"),
                ("/", "Search"),
                ("Space", "Toggle"),
            ];
            if !app.sources.active_query().value.is_empty() {
                pairs.push(("c", "Clear"));
            }
            if app.sources.active_dirty() {
                pairs.push(("Ctrl+S", "Save"));
            }
            pairs.push(("R", "Refresh"));
            pairs.push(("q", "Quit"));
            theme::hint_line(&pairs)
        }
        Tab::Activity => {
            if app.activity.limits_modal.is_some() {
                return theme::hint_line(&[
                    ("Tab/↑↓", "Field"),
                    ("Ctrl+U", "Clear"),
                    ("Enter", "Save"),
                    ("Esc", "Cancel"),
                ]);
            }
            if !app.activity_services_ready() && app.stack_status.is_some() {
                let mut pairs: Vec<(&'static str, &'static str)> = vec![("1-5", "Tabs")];
                if !app.stack_busy && !app.stack_all_ready() {
                    pairs.push(("s", "Start Services"));
                }
                pairs.push(("R", "Refresh"));
                pairs.push(("q", "Quit"));
                return theme::hint_line(&pairs);
            }
            let mut pairs: Vec<(&'static str, &'static str)> =
                vec![("Tab/hl", "Pane"), ("↑↓/jk", "Move")];
            if app.activity.limits_available {
                pairs.push(("L", "Limits"));
            }
            if app.activity.pane == ActivityPane::Requests
                && !app.activity.requests.requests.is_empty()
            {
                pairs.push(("t", "Retry"));
            }
            let has_selection = match app.activity.pane {
                ActivityPane::Downloads => !app.activity.downloads.is_empty(),
                ActivityPane::Requests => !app.activity.requests.requests.is_empty(),
            };
            if has_selection {
                pairs.push(("c", "Cancel"));
            }
            pairs.push(("R", "Refresh"));
            pairs.push(("q", "Quit"));
            theme::hint_line(&pairs)
        }
        Tab::Daemon => {
            let mut pairs: Vec<(&'static str, &'static str)> = vec![("1-5", "Tabs")];
            if app.daemon_service_installed {
                pairs.push(("u", "Remove Auto-Start"));
            } else {
                pairs.push(("i", "Enable Auto-Start"));
            }
            pairs.push(("R", "Refresh"));
            pairs.push(("?", "Help"));
            pairs.push(("q", "Quit"));
            theme::hint_line(&pairs)
        }
    }
}

fn draw_confirm_modal(f: &mut Frame, confirm: &ConfirmAction, area: Rect) {
    let rect = theme::centered_rect(54, 34, area);
    f.render_widget(Clear, rect);
    let block = theme::modal_block(confirm.title.clone(), theme::WARN);
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            format!(" {}", confirm.prompt),
            Style::default().fg(theme::TEXT),
        )),
        Line::from(""),
        Line::from(""),
        theme::hint_line(&[("y / Enter", "Confirm"), ("n / Esc", "Cancel")]),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn draw_help_modal(f: &mut Frame, area: Rect) {
    let rect = theme::centered_rect(92, 92, area);
    f.render_widget(Clear, rect);
    let block = theme::modal_block("Keyboard Shortcuts (Esc or ? to close)", theme::ACCENT);
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let heading = |text| Line::from(Span::styled(text, Style::default().fg(theme::ACCENT_ALT).add_modifier(Modifier::BOLD)));
    let lines = vec![
        heading(" Dashboard"),
        Line::from("  1–5 or [ ]    Switch tabs       w           Setup Wizard"),
        Line::from("  Tab / ← →     Switch panes      ↑ ↓ or j k  Move selection"),
        Line::from("  R             Refresh           q / Ctrl+C  Quit console"),
        heading(" Stack"),
        Line::from("  o             Open web UI       Enter       Service logs"),
        Line::from("  s / x / r     Start / stop / restart services"),
        heading(" Setup Wizard"),
        Line::from("  Tab / n / →   Next step         Shift+Tab / p / ←   Back"),
        Line::from("  Esc           Exit setup        a           Advanced fields"),
        Line::from("  Enter         Edit field or apply on Review"),
        heading(" Forms and Settings"),
        Line::from("  Enter / Space Edit or toggle    Esc         Cancel edit / close"),
        Line::from("  Ctrl+R        Mask / reveal     d           Pick media disk"),
        Line::from("  Ctrl+S / D    Apply / discard Settings edits"),
        heading(" Sources, Activity and Daemon"),
        Line::from("  / or c        Search / clear    Ctrl+S      Save sources"),
        Line::from("  L / t / c     Speed limits / retry search / cancel request"),
        Line::from("  i / u         Enable / remove daemon auto-start"),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

#[allow(dead_code)]
fn _sources_kind_label(kind: SourcesKind) -> &'static str {
    match kind {
        SourcesKind::Indexers => "Indexers",
        SourcesKind::SubtitleProviders => "Subtitle Providers",
    }
}
