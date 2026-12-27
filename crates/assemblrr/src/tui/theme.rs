use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};

/// Cohesive, SSH-safe palette that stays legible on both truecolor and 256-color terminals.
pub const ACCENT: Color = Color::Cyan;
pub const ACCENT_ALT: Color = Color::LightCyan;
pub const OK: Color = Color::Green;
pub const WARN: Color = Color::Yellow;
pub const ERR: Color = Color::Red;
pub const TEXT: Color = Color::White;
pub const MUTED: Color = Color::DarkGray;
pub const SUBTLE: Color = Color::Gray;
pub const SURFACE_HL: Color = Color::Rgb(28, 36, 48);
pub const MODAL_BG: Color = Color::Rgb(18, 22, 30);

pub const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner(tick: u64) -> &'static str {
    SPINNER_FRAMES[(tick as usize) % SPINNER_FRAMES.len()]
}

pub fn panel(title: impl Into<String>, focused: bool) -> Block<'static> {
    let border_color = if focused { ACCENT } else { MUTED };
    let title_style = if focused {
        Style::default().fg(ACCENT_ALT).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(SUBTLE).add_modifier(Modifier::BOLD)
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .title(Span::styled(format!(" {} ", title.into()), title_style))
}

pub fn modal_block(title: impl Into<String>, accent: Color) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Double)
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(MODAL_BG))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ))
}

pub fn highlight_style() -> Style {
    Style::default()
        .bg(SURFACE_HL)
        .fg(TEXT)
        .add_modifier(Modifier::BOLD)
}

pub fn state_badge(state: &str, ready: bool) -> (&'static str, Color) {
    if ready || state == "healthy" || state == "ready" {
        ("●", OK)
    } else if matches!(state, "starting" | "configuring" | "warning" | "pending") {
        ("◐", WARN)
    } else {
        ("○", ERR)
    }
}

pub fn human_state_label(state: &str, ready: bool) -> &'static str {
    if ready || state == "healthy" || state == "ready" {
        "Healthy"
    } else {
        match state {
            "starting" => "Starting",
            "configuring" => "Configuring",
            "running" => "Running",
            "unhealthy" => "Unhealthy",
            "exited" | "stopped" | "created" => "Stopped",
            "warning" => "Warning",
            _ => "Offline",
        }
    }
}

pub fn key_hint(key: &'static str, label: &'static str) -> Vec<Span<'static>> {
    vec![
        Span::styled(
            format!(" {key} "),
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {label}  "), Style::default().fg(SUBTLE)),
    ]
}

pub fn hint_line(pairs: &[(&'static str, &'static str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (k, l) in pairs {
        spans.extend(key_hint(k, l));
    }
    Line::from(spans)
}

pub fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= GIB * 1024.0 {
        format!("{:.1} TB", b / (GIB * 1024.0))
    } else if b >= GIB {
        format!("{:.1} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_speed(bps: Option<u64>) -> String {
    match bps {
        Some(0) | None => "—".to_string(),
        Some(v) => format!("{}/s", format_bytes(v)),
    }
}

pub fn format_eta(secs: Option<u64>) -> String {
    match secs {
        None | Some(0) => "—".to_string(),
        Some(s) if s >= 3600 => format!("{}h {}m", s / 3600, (s % 3600) / 60),
        Some(s) if s >= 60 => format!("{}m {}s", s / 60, s % 60),
        Some(s) => format!("{s}s"),
    }
}

pub fn colorize_log_line(line: &str) -> Line<'static> {
    let owned = line.to_string();
    let upper = owned.to_ascii_uppercase();
    if owned.starts_with("---") && owned.ends_with("---") {
        return Line::from(Span::styled(
            owned,
            Style::default().fg(ACCENT_ALT).add_modifier(Modifier::BOLD),
        ));
    }
    if upper.contains("ERROR")
        || upper.contains("[ERR]")
        || upper.contains("FATAL")
        || upper.contains("[FTL]")
    {
        return Line::from(Span::styled(owned, Style::default().fg(ERR)));
    }
    if upper.contains("WARN") || upper.contains("[WRN]") {
        return Line::from(Span::styled(owned, Style::default().fg(WARN)));
    }
    if upper.contains("[INF]") || upper.contains(" INFO ") || upper.starts_with("Status=") {
        return Line::from(Span::styled(owned, Style::default().fg(OK)));
    }
    if upper.contains("DEBUG") || upper.contains("[DBG]") || upper.contains("[TRC]") {
        return Line::from(Span::styled(owned, Style::default().fg(MUTED)));
    }
    Line::from(Span::styled(owned, Style::default().fg(SUBTLE)))
}
