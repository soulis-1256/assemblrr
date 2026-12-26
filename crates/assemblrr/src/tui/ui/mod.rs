pub mod activity;
pub mod settings;
pub mod setup;
pub mod sources;
pub mod stack;
pub mod system;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Tabs, Wrap};
use ratatui::Frame;

use crate::tui::app::{App, ConfirmAction, Mode, Tab, ToastLevel};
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
            Tab::System => system::draw_system_tab(f, app, chunks[1]),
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
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(26), Constraint::Min(30), Constraint::Length(20)])
        .split(area);

    let brand = Paragraph::new(Line::from(vec![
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
    ]))
    .block(theme::panel("Stack Console", false));
    f.render_widget(brand, cols[0]);

    if matches!(app.mode, Mode::Dashboard) {
        let titles: Vec<Line> = Tab::ALL
            .iter()
            .enumerate()
            .map(|(i, t)| Line::from(format!(" {}:{} ", i + 1, t.label())))
            .collect();
        let selected = Tab::ALL.iter().position(|t| *t == app.tab).unwrap_or(0);
        let tabs = Tabs::new(titles)
            .select(selected)
            .style(Style::default().fg(theme::SUBTLE))
            .highlight_style(
                Style::default()
                    .fg(theme::ACCENT_ALT)
                    .bg(theme::SURFACE_HL)
                    .add_modifier(Modifier::BOLD),
            )
            .divider("│")
            .block(theme::panel("Navigation", false));
        f.render_widget(tabs, cols[1]);
    } else {
        let mode_title = match app.mode {
            Mode::SetupWizard => "Guided First-Time Setup (CLI/Server Mode — Seerr enabled by default)",
            Mode::ApplyProgress(_) => "Deploying & Wiring Media Stack",
            Mode::Dashboard => "",
        };
        let p = Paragraph::new(format!(" {mode_title}"))
            .style(Style::default().fg(theme::ACCENT))
            .block(theme::panel("Mode", false));
        f.render_widget(p, cols[1]);
    }

    let (dot, color, status_txt) = if app.ws_connected {
        ("●", theme::OK, "daemon live")
    } else {
        ("◐", theme::WARN, "connecting")
    };
    let status = Paragraph::new(Line::from(vec![
        Span::styled(format!(" {dot} "), Style::default().fg(color)),
        Span::styled(status_txt, Style::default().fg(color)),
    ]))
    .block(theme::panel(format!(":{}", app.port), false));
    f.render_widget(status, cols[2]);
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let hints = match &app.mode {
        Mode::SetupWizard => {
            if let Some(form) = &app.wizard_form {
                if form.editing_text {
                    theme::hint_line(&[
                        ("Enter", "Save Field"),
                        ("Esc", "Cancel Edit"),
                        ("Ctrl+R", "Reveal Secret"),
                    ])
                } else if form.picker.is_some() {
                    theme::hint_line(&[
                        ("j/k", "Move"),
                        ("Space/Enter", "Toggle/Select"),
                        ("Esc", "Close Picker"),
                    ])
                } else if form.review_step {
                    theme::hint_line(&[
                        ("Enter", "Deploy Stack"),
                        ("p/Bksp", "Prev Step"),
                        ("?", "Help"),
                        ("q", "Quit"),
                    ])
                } else {
                    theme::hint_line(&[
                        ("j/k", "Field"),
                        ("Enter", "Edit"),
                        ("←/→", "Option"),
                        ("n", "Next Step"),
                        ("p", "Prev Step"),
                        ("a", "Advanced"),
                        ("d", "Disks"),
                        ("q", "Quit"),
                    ])
                }
            } else {
                theme::hint_line(&[("q", "Quit")])
            }
        }
        Mode::ApplyProgress(_) => theme::hint_line(&[
            ("Enter/Esc", "Done"),
            ("r", "Resume"),
            ("e", "Edit Settings"),
            ("q", "Quit"),
        ]),
        Mode::Dashboard => theme::hint_line(&[
            ("1-5/Tab", "Switch Tab"),
            ("j/k", "Move"),
            ("R", "Refresh"),
            ("?", "Help"),
            ("q", "Quit"),
        ]),
    };
    f.render_widget(Paragraph::new(hints), area);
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
    let rect = theme::centered_rect(68, 72, area);
    f.render_widget(Clear, rect);
    let block = theme::modal_block("Keyboard Shortcuts (Esc or ? to close)", theme::ACCENT);
    let inner = block.inner(rect);
    f.render_widget(block, rect);

    let lines = vec![
        Line::from(Span::styled(
            " Global",
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  1..5 / Tab / Shift+Tab   Switch tabs (Stack, Settings, Sources, Activity, System)"),
        Line::from("  j / k or ↑ / ↓           Navigate rows or form fields"),
        Line::from("  R                        Refresh current tab"),
        Line::from("  ?                        Toggle this help overlay"),
        Line::from("  q / Ctrl+C               Quit TUI (daemon & containers keep running)"),
        Line::from(""),
        Line::from(Span::styled(
            " Stack Tab",
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  s / x / r                Start / Stop / Restart Docker Compose stack"),
        Line::from("  Enter / l                Inspect scrollable colorized logs for selected service"),
        Line::from(""),
        Line::from(Span::styled(
            " Setup Wizard & Settings",
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  Enter / Space            Edit text field, toggle switch, or open option picker"),
        Line::from("  ← / →                    Cycle Select options inline; [ / ] switch settings category"),
        Line::from("  n / p                    Next / Previous step in Setup Wizard"),
        Line::from("  a                        Toggle Express vs. Advanced fields"),
        Line::from("  d                        Pick mounted disk on Storage step"),
        Line::from("  Ctrl+S / D               Save & Apply / Discard in Settings"),
        Line::from("  Ctrl+R                   Reveal / mask password fields"),
        Line::from(""),
        Line::from(Span::styled(
            " Sources & Activity",
            Style::default()
                .fg(theme::ACCENT_ALT)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from("  /                        Search Prowlarr indexers or Bazarr subtitle providers"),
        Line::from("  i / b                    Switch between Indexers and Subtitle Providers"),
        Line::from("  f                        Switch Activity focus (Downloads ↔ Pending Requests)"),
        Line::from("  L                        Edit qBittorrent Download/Upload speed limits"),
        Line::from("  t / c                    Retry search / Cancel selected download or pending request"),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}
