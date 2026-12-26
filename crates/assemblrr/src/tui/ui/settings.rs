use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, Paragraph};
use ratatui::Frame;

use crate::tui::app::App;
use crate::tui::theme;
use crate::tui::ui::setup::{draw_form_fields_panel, draw_form_picker_modal};

pub fn draw_settings_tab(f: &mut Frame, app: &App, area: Rect) {
    let Some(form) = &app.settings_form else {
        let p = Paragraph::new(format!(
            " {} Loading settings schema from daemon…",
            theme::spinner(app.tick)
        ))
        .style(Style::default().fg(theme::ACCENT))
        .block(theme::panel("Settings", true));
        f.render_widget(p, area);
        return;
    };

    let dirty = form.is_dirty() || form.replace_id.is_some();
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(10),
            Constraint::Length(if dirty { 3 } else { 0 }),
        ])
        .split(area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(28), Constraint::Min(44)])
        .split(vert[0]);

    let items: Vec<ListItem> = form
        .schema
        .steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let active = i == form.step_idx;
            let modified = form.step_dirty(step);
            let marker = if active { "▶ " } else { "  " };
            let dot = if modified { " *" } else { "" };
            let style = if active {
                Style::default()
                    .fg(theme::ACCENT_ALT)
                    .bg(theme::SURFACE_HL)
                    .add_modifier(Modifier::BOLD)
            } else if modified {
                Style::default().fg(theme::WARN)
            } else {
                Style::default().fg(theme::SUBTLE)
            };
            ListItem::new(Line::from(vec![
                Span::styled(marker, Style::default().fg(theme::ACCENT)),
                Span::styled(format!("{}{}", step.title, dot), style),
            ]))
        })
        .collect();

    let sidebar_title = if app.settings_focus_sidebar {
        "Categories (focused)"
    } else {
        "Categories ([/])"
    };
    let sidebar = List::new(items).block(theme::panel(sidebar_title, app.settings_focus_sidebar));
    f.render_widget(sidebar, cols[0]);

    draw_form_fields_panel(f, app, form, cols[1], true);

    if dirty {
        let label = if form.replace_id.is_some() {
            " Reviewing interrupted changes — Save & Apply will replace the pending job.  "
        } else {
            " Unsaved settings changes — diff-aware apply will only touch affected services.  "
        };
        let mut spans = vec![Span::styled(
            label,
            Style::default()
                .fg(theme::WARN)
                .add_modifier(Modifier::BOLD),
        )];
        spans.extend(theme::key_hint("Ctrl+S", "Save & Apply"));
        spans.extend(theme::key_hint("D", "Discard"));
        let bar = Paragraph::new(Line::from(spans))
            .block(theme::panel("Pending Edits", false));
        f.render_widget(bar, vert[1]);
    }

    if form.picker.is_some() {
        draw_form_picker_modal(f, form, area);
    }
}
