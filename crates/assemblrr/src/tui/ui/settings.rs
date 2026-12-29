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
        let p = Paragraph::new(format!(" {} Loading settings…", theme::spinner(app.tick)))
            .style(Style::default().fg(theme::ACCENT))
            .block(theme::panel("Settings", true));
        f.render_widget(p, area);
        return;
    };

    let dirty = form.is_dirty() || form.replace_id.is_some();
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(8),
            Constraint::Length(if dirty { 3 } else { 0 }),
        ])
        .split(area);

    if vert[0].width >= 82 {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(24), Constraint::Min(44)])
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
                    Span::styled(
                        theme::truncate_str(&format!("{}{}", step.title, dot), 20),
                        style,
                    ),
                ]))
            })
            .collect();

        let sidebar = List::new(items).block(theme::panel("Categories", app.settings_focus_sidebar));
        f.render_widget(sidebar, cols[0]);

        draw_form_fields_panel(f, app, form, cols[1], true, !app.settings_focus_sidebar);
    } else {
        // Narrow terminal: collapse sidebar into a compact top category strip so
        // the form fields get the full terminal width.
        let stacked = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(3), Constraint::Min(6)])
            .split(vert[0]);

        let total = form.schema.steps.len().max(1);
        let cur_title = form
            .current_step()
            .map(|s| {
                let mark = if form.step_dirty(s) { " *" } else { "" };
                format!("{}{}", s.title, mark)
            })
            .unwrap_or_default();
        let cat_title = if app.settings_focus_sidebar {
            "Categories (↑↓ switch · Enter edit)"
        } else {
            "Category (Tab to switch)"
        };
        let inner_w = usize::from(stacked[0].width.saturating_sub(2));
        let counter = format!(" [{}/{}] ", form.step_idx + 1, total);
        let cur_avail = inner_w.saturating_sub(counter.chars().count() + 6).max(8);

        let mut spans = vec![
            Span::styled(counter, Style::default().fg(theme::MUTED)),
            Span::styled("◀ ", Style::default().fg(theme::MUTED)),
            Span::styled(
                format!(" {} ", theme::truncate_str(&cur_title, cur_avail)),
                Style::default()
                    .fg(theme::ACCENT_ALT)
                    .bg(theme::SURFACE_HL)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ▶", Style::default().fg(theme::MUTED)),
        ];
        if inner_w >= 48 {
            let next_idx = (form.step_idx + 1) % total;
            if next_idx != form.step_idx {
                if let Some(next_step) = form.schema.steps.get(next_idx) {
                    let used: usize = spans.iter().map(|s| s.width()).sum();
                    let rem = inner_w.saturating_sub(used + 3);
                    if rem >= 8 {
                        spans.push(Span::styled(" · ", Style::default().fg(theme::MUTED)));
                        spans.push(Span::styled(
                            theme::truncate_str(&next_step.title, rem),
                            Style::default().fg(theme::SUBTLE),
                        ));
                    }
                }
            }
        }
        let cat_bar = Paragraph::new(Line::from(spans))
            .block(theme::panel(cat_title, app.settings_focus_sidebar));
        f.render_widget(cat_bar, stacked[0]);

        draw_form_fields_panel(f, app, form, stacked[1], true, !app.settings_focus_sidebar);
    }

    if dirty {
        let inner_w = vert[1].width.saturating_sub(2);
        let label = if inner_w >= 76 {
            if form.replace_id.is_some() {
                " Reviewing interrupted setup — applying replaces unfinished run. "
            } else {
                " Unsaved changes — only affected services will restart. "
            }
        } else if form.replace_id.is_some() {
            " Unfinished run "
        } else {
            " Unsaved changes "
        };
        let label_w = label.chars().count() as u16;
        let hints = theme::fit_hint_line(
            &[("Ctrl+S", "Apply"), ("D", "Discard")],
            inner_w.saturating_sub(label_w),
        );
        let mut spans = vec![Span::styled(
            label,
            Style::default()
                .fg(theme::WARN)
                .add_modifier(Modifier::BOLD),
        )];
        spans.extend(hints.spans);
        let bar = Paragraph::new(Line::from(spans)).block(theme::panel("Unsaved Changes", false));
        f.render_widget(bar, vert[1]);
    }

    if form.picker.is_some() {
        draw_form_picker_modal(f, form, area);
    }
}
