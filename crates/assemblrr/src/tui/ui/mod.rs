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

const MIN_TERM_WIDTH: u16 = 36;
const MIN_TERM_HEIGHT: u16 = 12;

pub fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    if area.width < MIN_TERM_WIDTH || area.height < MIN_TERM_HEIGHT {
        draw_too_small(f, area);
        return;
    }

    let header_h = if area.height >= 18 { 3 } else { 1 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_h),
            Constraint::Min(6),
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
        let msg = theme::truncate_str(&format!(" {}", toast.message), usize::from(chunks[2].width));
        let p = Paragraph::new(msg).style(Style::default().fg(color).add_modifier(Modifier::BOLD));
        f.render_widget(p, chunks[2]);
    }

    draw_footer(f, app, chunks[3]);

    if app.show_recovery_modal && app.setup_recovery.is_some() {
        setup::draw_recovery_modal(f, app, area);
    }
    if let Some(confirm) = &app.confirm_modal {
        draw_confirm_modal(f, confirm, area);
    }
    if app.show_ssh_modal {
        system::draw_ssh_tunnel_modal(f, app, area);
    }
    if app.show_help {
        draw_help_modal(f, area);
    }
}

fn draw_too_small(f: &mut Frame, area: Rect) {
    let msg = vec![
        Line::from(Span::styled(
            "Terminal too small",
            Style::default()
                .fg(theme::WARN)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!("{}×{} (need ≥{MIN_TERM_WIDTH}×{MIN_TERM_HEIGHT})", area.width, area.height),
            Style::default().fg(theme::SUBTLE),
        )),
    ];
    let p = Paragraph::new(msg)
        .alignment(ratatui::layout::Alignment::Center)
        .wrap(Wrap { trim: true });
    let y = area.y + area.height.saturating_sub(2) / 2;
    let rect = Rect::new(area.x, y, area.width, area.height.min(3));
    f.render_widget(p, rect);
}

fn build_tabs_line(
    app: &App,
    pad: &str,
    space_before_dot: bool,
    abbreviate_inactive: bool,
    dot: &'static str,
    dot_color: ratatui::style::Color,
) -> Line<'static> {
    let mut tabs = Line::default();
    for (i, tab) in Tab::ALL.into_iter().enumerate() {
        if i > 0 {
            tabs.push_span(Span::styled("│", Style::default().fg(theme::MUTED)));
        }
        let dirty_mark = match tab {
            Tab::Settings if app.settings_form.as_ref().is_some_and(|f| f.is_dirty()) => "*",
            Tab::Sources if app.sources.has_any_dirty() => "*",
            _ => "",
        };
        let style = if tab == app.tab {
            Style::default()
                .fg(theme::ACCENT_ALT)
                .bg(theme::SURFACE_HL)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::SUBTLE)
        };
        let label = if abbreviate_inactive && tab != app.tab {
            tab.short_label()
        } else {
            tab.label()
        };
        let end = if tab == Tab::Daemon {
            if space_before_dot { " " } else { "" }
        } else {
            pad
        };
        tabs.push_span(Span::styled(
            format!("{pad}{}:{label}{dirty_mark}{end}", i + 1),
            style,
        ));
        if tab == Tab::Daemon {
            tabs.push_span(Span::styled(format!("{dot}{pad}"), style.fg(dot_color)));
        }
    }
    tabs
}

fn render_dashboard_nav_inner(
    f: &mut Frame,
    app: &App,
    inner: Rect,
    dot: &'static str,
    dot_color: ratatui::style::Color,
    wide_mode: bool,
) {
    let avail = usize::from(inner.width);
    if avail == 0 {
        return;
    }

    let pad = if wide_mode { " " } else { "" };
    let shortcut = Line::from(vec![
        Span::styled("w:", Style::default().fg(theme::ACCENT_ALT)),
        Span::styled(
            if wide_mode { "Setup Wizard " } else { "Setup " },
            Style::default().fg(theme::SUBTLE),
        ),
    ]);
    let tight_shortcut = Line::from(vec![
        Span::styled("w:", Style::default().fg(theme::ACCENT_ALT)),
        Span::styled("Setup", Style::default().fg(theme::SUBTLE)),
    ]);

    // Pick the widest tab + shortcut representation that fits without collision.
    let full_tabs_spaced = build_tabs_line(app, pad, true, false, dot, dot_color);
    let (tabs, chosen_shortcut) = if full_tabs_spaced.width() + 1 + shortcut.width() <= avail {
        (full_tabs_spaced, Some(shortcut))
    } else if full_tabs_spaced.width() + 1 + tight_shortcut.width() <= avail {
        (full_tabs_spaced, Some(tight_shortcut))
    } else {
        let full_tabs_tight = build_tabs_line(app, "", false, false, dot, dot_color);
        if full_tabs_tight.width() + 1 + tight_shortcut.width() <= avail {
            (full_tabs_tight, Some(tight_shortcut))
        } else if full_tabs_spaced.width() <= avail {
            (full_tabs_spaced, None)
        } else if full_tabs_tight.width() <= avail {
            (full_tabs_tight, None)
        } else {
            // Ultra-narrow terminal: keep active tab full, abbreviate inactive tabs.
            let abbrev = build_tabs_line(app, "", false, true, dot, dot_color);
            if abbrev.width() + 1 + tight_shortcut.width() <= avail {
                (abbrev, Some(tight_shortcut))
            } else if abbrev.width() <= avail {
                (abbrev, None)
            } else {
                let idx = Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0) + 1;
                let single = Line::from(vec![
                    Span::styled(
                        format!("◀ {idx}/5 {} ", app.tab.label()),
                        Style::default()
                            .fg(theme::ACCENT_ALT)
                            .bg(theme::SURFACE_HL)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{dot} ▶"), Style::default().fg(dot_color)),
                ]);
                (single, None)
            }
        }
    };

    if let Some(sc) = chosen_shortcut {
        let sc_w = sc.width() as u16;
        let [tab_area, shortcut_area] = Layout::horizontal([
            Constraint::Min(0),
            Constraint::Length(sc_w),
        ])
        .areas(inner);
        f.render_widget(tabs, tab_area);
        f.render_widget(sc, shortcut_area);
    } else {
        f.render_widget(tabs, inner);
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    // Reserve room for all five tabs, two unsaved markers and the wizard shortcut.
    const FULL_NAV_WIDTH: u16 = 80;
    const TWO_BOX_MIN_WIDTH: u16 = 76;
    const VERSION: &str = concat!(" v", env!("CARGO_PKG_VERSION"), " ");

    let (dot, dot_color) = if app.ws_connected {
        ("●", theme::OK)
    } else {
        ("◐", theme::WARN)
    };

    // Short terminal height: render a sleek single-row borderless bar to save 2 rows.
    if area.height < 3 {
        if matches!(app.mode, Mode::Dashboard) {
            render_dashboard_nav_inner(f, app, area, dot, dot_color, false);
        } else {
            let mode_title = match app.mode {
                Mode::SetupWizard => "Guided Setup",
                Mode::ApplyProgress(_) => "Applying Configuration",
                Mode::Dashboard => "",
            };
            let line = Line::from(vec![
                Span::styled(
                    " assemblrr ",
                    Style::default()
                        .fg(theme::ACCENT_ALT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("│ ", Style::default().fg(theme::MUTED)),
                Span::styled(
                    format!("{mode_title}  "),
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(dot, Style::default().fg(dot_color)),
            ]);
            f.render_widget(Paragraph::new(line), area);
        }
        return;
    }

    // Narrow terminal width (< 76 cols): unify brand + navigation into a single bordered
    // bar so all 5 tabs and the active indicator stay visible without overlapping.
    if area.width < TWO_BOX_MIN_WIDTH {
        if matches!(app.mode, Mode::Dashboard) {
            let block = theme::panel("assemblrr", false);
            let inner = block.inner(area);
            f.render_widget(block, area);
            render_dashboard_nav_inner(f, app, inner, dot, dot_color, false);
        } else {
            let mode_title = match app.mode {
                Mode::SetupWizard => "Guided Setup",
                Mode::ApplyProgress(_) => "Applying Configuration",
                Mode::Dashboard => "",
            };
            let p = Paragraph::new(Line::from(vec![
                Span::styled(
                    format!(" {mode_title}  "),
                    Style::default()
                        .fg(theme::ACCENT)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(dot, Style::default().fg(dot_color)),
                Span::styled(
                    if app.ws_connected {
                        " live"
                    } else {
                        " connecting"
                    },
                    Style::default().fg(dot_color),
                ),
            ]))
            .block(theme::panel("assemblrr", false));
            f.render_widget(p, area);
        }
        return;
    }

    let mut brand = Line::from(Span::styled(
        " assemblrr",
        Style::default()
            .fg(theme::ACCENT_ALT)
            .add_modifier(Modifier::BOLD),
    ));
    let version_width = (brand.width() + VERSION.len()) as u16 + 2;
    let brand_width = if area.width >= version_width + FULL_NAV_WIDTH + 2 {
        brand.push_span(Span::styled(VERSION, Style::default().fg(theme::MUTED)));
        version_width
    } else {
        14
    };
    let [console, nav] =
        Layout::horizontal([Constraint::Length(brand_width), Constraint::Min(40)]).areas(area);
    f.render_widget(
        Paragraph::new(brand).block(theme::panel("Console", false)),
        console,
    );

    if matches!(app.mode, Mode::Dashboard) {
        let block = theme::panel("Navigation", false);
        let inner = block.inner(nav);
        f.render_widget(block, nav);
        let wide_mode = inner.width >= FULL_NAV_WIDTH;
        render_dashboard_nav_inner(f, app, inner, dot, dot_color, wide_mode);
    } else {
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
        f.render_widget(p, nav);
    }
}

fn picker_hint_pairs(form: &SchemaForm) -> Vec<(&'static str, &'static str)> {
    if matches!(form.picker, Some((PickerKind::MultiSelect, _))) {
        vec![("↑↓", "Move"), ("Space", "Toggle"), ("Enter/Esc", "Close")]
    } else {
        vec![
            ("↑↓/jk", "Move"),
            ("Space/Enter", "Select"),
            ("Esc", "Close"),
        ]
    }
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let pairs: Vec<(&'static str, &'static str)> = if app.show_help {
        vec![("Esc/?", "Close Help")]
    } else if app.show_ssh_modal {
        vec![("c", "Copy Command"), ("↑↓", "Scroll"), ("Esc", "Close")]
    } else {
        match &app.mode {
            Mode::SetupWizard => {
                let exit = if app.health.as_ref().is_some_and(|h| h.installed) {
                    "Exit"
                } else {
                    "Quit"
                };
                if let Some(form) = &app.wizard_form {
                    if form.editing_text {
                        vec![
                            ("Enter", "Save"),
                            ("Esc", "Cancel"),
                            ("←/→", "Cursor"),
                            ("Ctrl+U", "Clear"),
                            ("Ctrl+R", "Reveal"),
                        ]
                    } else if form.picker.is_some() {
                        picker_hint_pairs(form)
                    } else if form.review_step {
                        vec![
                            ("Enter", "Start Setup"),
                            ("↑↓", "Scroll"),
                            ("Shift+Tab", "Back"),
                            ("Esc", exit),
                            ("q", "Quit"),
                        ]
                    } else {
                        let mut p = vec![
                            ("Tab", "Next"),
                            ("Shift+Tab", "Back"),
                            ("Enter", "Edit"),
                            ("↑↓", "Field"),
                            ("Esc", exit),
                        ];
                        if form.can_pick_disk() {
                            p.push(("d", "Disks"));
                        }
                        p.push(("?", "Help"));
                        p
                    }
                } else {
                    vec![("R", "Retry"), ("Esc", exit), ("q", "Quit")]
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
                pairs
            }
            Mode::Dashboard => dashboard_footer_pairs(app),
        }
    };

    let hints = theme::fit_hint_line(&pairs, area.width);
    f.render_widget(Paragraph::new(hints), area);
}

fn dashboard_footer_pairs(app: &App) -> Vec<(&'static str, &'static str)> {
    match app.tab {
        Tab::Stack => {
            if app.logs_view.is_some() {
                return vec![
                    ("↑↓/jk", "Scroll"),
                    ("PgUp/PgDn", "Page"),
                    ("g/G", "Top/Bottom"),
                    ("t", "Lines"),
                    ("R", "Refresh"),
                    ("Esc", "Close"),
                ];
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
            pairs
        }
        Tab::Settings => {
            if let Some(form) = &app.settings_form {
                if form.editing_text {
                    return vec![
                        ("Enter", "Save"),
                        ("Esc", "Cancel"),
                        ("←/→", "Cursor"),
                        ("Ctrl+U", "Clear"),
                        ("Ctrl+R", "Reveal"),
                    ];
                }
                if form.picker.is_some() {
                    return picker_hint_pairs(form);
                }
                let mut pairs: Vec<(&'static str, &'static str)> = vec![
                    ("Tab", "Pane"),
                    ("↑↓", "Move"),
                    (
                        "Enter",
                        if app.settings_focus_sidebar {
                            "Open"
                        } else {
                            "Edit"
                        },
                    ),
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
                pairs
            } else {
                vec![("1-5", "Tabs"), ("?", "Help"), ("q", "Quit")]
            }
        }
        Tab::Sources => {
            if app.sources.searching {
                return vec![
                    ("Enter", "Search"),
                    ("Esc", "Cancel"),
                    ("←/→", "Cursor"),
                    ("Ctrl+U", "Clear"),
                ];
            }
            if !app.sources.active_ready() {
                let mut pairs: Vec<(&'static str, &'static str)> = vec![("Tab", "Sub-tab")];
                if !app.stack_busy && !app.stack_all_ready() {
                    pairs.push(("s", "Start Services"));
                }
                pairs.push(("R", "Retry"));
                pairs.push(("?", "Help"));
                pairs.push(("q", "Quit"));
                return pairs;
            }
            let mut pairs: Vec<(&'static str, &'static str)> =
                vec![("Tab", "Sub-tab"), ("/", "Search"), ("Space", "Toggle")];
            if !app.sources.active_query().value.is_empty() {
                pairs.push(("c", "Clear"));
            }
            if app.sources.active_dirty() {
                pairs.push(("Ctrl+S", "Save"));
            }
            pairs.push(("R", "Refresh"));
            pairs.push(("?", "Help"));
            pairs.push(("q", "Quit"));
            pairs
        }
        Tab::Activity => {
            if app.activity.limits_modal.is_some() {
                return vec![
                    ("Tab/↑↓", "Field"),
                    ("Ctrl+U", "Clear"),
                    ("Enter", "Save"),
                    ("Esc", "Cancel"),
                ];
            }
            if !app.activity_services_ready() && app.stack_status.is_some() {
                let mut pairs: Vec<(&'static str, &'static str)> = vec![];
                if !app.stack_busy && !app.stack_all_ready() {
                    pairs.push(("s", "Start Services"));
                }
                pairs.push(("R", "Refresh"));
                pairs.push(("?", "Help"));
                pairs.push(("q", "Quit"));
                return pairs;
            }
            let mut pairs: Vec<(&'static str, &'static str)> =
                vec![("Tab", "Pane"), ("↑↓", "Move")];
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
            pairs.push(("?", "Help"));
            pairs.push(("q", "Quit"));
            pairs
        }
        Tab::Daemon => {
            let mut pairs: Vec<(&'static str, &'static str)> = vec![("t", "SSH Tunnel")];
            if app.daemon_service_installed {
                pairs.push(("u", "Remove Auto-Start"));
            } else {
                pairs.push(("i", "Enable Auto-Start"));
            }
            pairs.push(("R", "Refresh"));
            pairs.push(("?", "Help"));
            pairs.push(("q", "Quit"));
            pairs
        }
    }
}

fn draw_confirm_modal(f: &mut Frame, confirm: &ConfirmAction, area: Rect) {
    let rect = theme::modal_rect(54, 9, area);
    f.render_widget(Clear, rect);
    let block = theme::modal_block(confirm.title.clone(), theme::WARN);
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(1)])
        .split(inner);

    let body = Paragraph::new(vec![
        Line::from(""),
        Line::from(Span::styled(
            format!(" {}", confirm.prompt),
            Style::default().fg(theme::TEXT),
        )),
    ])
    .wrap(Wrap { trim: true });
    f.render_widget(body, chunks[0]);

    let footer = theme::fit_hint_line(&[("y/Enter", "Confirm"), ("n/Esc", "Cancel")], chunks[1].width);
    f.render_widget(Paragraph::new(footer), chunks[1]);
}

fn draw_help_modal(f: &mut Frame, area: Rect) {
    let rect = theme::modal_rect(72, 24, area);
    f.render_widget(Clear, rect);
    let block = theme::modal_block("Keyboard Shortcuts (Esc or ? to close)", theme::ACCENT);
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let heading = |text: &'static str| {
        Line::from(Span::styled(
            text,
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        ))
    };

    let lines = if inner.width >= 60 {
        vec![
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
            Line::from("  L / t / c     Limits / retry search / cancel request"),
            Line::from("  t / c         SSH tunnel / copy tunnel command (Daemon)"),
            Line::from("  i / u         Enable / remove daemon auto-start"),
        ]
    } else {
        vec![
            heading(" Dashboard"),
            Line::from("  1-5 / [ ]    Switch tabs"),
            Line::from("  w            Setup Wizard"),
            Line::from("  Tab / ← →    Switch panes"),
            Line::from("  ↑↓ / j k     Move selection"),
            Line::from("  R / q        Refresh / Quit"),
            heading(" Stack"),
            Line::from("  o / Enter    Open Web UI / Logs"),
            Line::from("  s / x / r    Start / Stop / Restart"),
            heading(" Settings & Wizard"),
            Line::from("  Enter/Space  Edit or toggle"),
            Line::from("  Ctrl+S / D   Apply / Discard edits"),
            Line::from("  Ctrl+R / d   Reveal secret / Disks"),
            Line::from("  Tab / ←→     Next / Back (Wizard)"),
            heading(" Sources, Activity & Daemon"),
            Line::from("  / / c        Search / Clear filter"),
            Line::from("  L / t / c    Limits / Retry / Cancel"),
            Line::from("  t / c        SSH tunnel / Copy cmd"),
            Line::from("  i / u        Enable / Remove auto-start"),
        ]
    };
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

#[allow(dead_code)]
fn _sources_kind_label(kind: SourcesKind) -> &'static str {
    match kind {
        SourcesKind::Indexers => "Indexers",
        SourcesKind::SubtitleProviders => "Subtitle Providers",
    }
}
