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

fn build_hint_line(pairs: &[(&'static str, &'static str)], pad_key: bool, gap: &'static str) -> Line<'static> {
    let mut spans = Vec::with_capacity(pairs.len() * 2);
    for (i, (k, l)) in pairs.iter().enumerate() {
        let key_text = if pad_key {
            format!(" {k} ")
        } else {
            (*k).to_string()
        };
        let tail = if i + 1 == pairs.len() { "" } else { gap };
        spans.push(Span::styled(
            key_text,
            Style::default()
                .fg(Color::Black)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {l}{tail}"),
            Style::default().fg(SUBTLE),
        ));
    }
    Line::from(spans)
}

/// Renders a key-hint bar that adapts cleanly to `max_width`, tightening spacing
/// before pruning lower-priority hints so badges are never half-clipped.
pub fn fit_hint_line(pairs: &[(&'static str, &'static str)], max_width: u16) -> Line<'static> {
    let budget = usize::from(max_width);
    if pairs.is_empty() || budget == 0 {
        return Line::default();
    }

    let full = hint_line(pairs);
    if full.width() <= budget {
        return full;
    }

    let tight = build_hint_line(pairs, true, " ");
    if tight.width() <= budget {
        return tight;
    }

    let compact = build_hint_line(pairs, false, " ");
    if compact.width() <= budget {
        return compact;
    }

    // Preserve essential trailing hints (Help / Quit / Esc) and greedily pack
    // leading contextual actions into whatever width remains.
    let is_priority = |k: &str| matches!(k, "?" | "q" | "Esc" | "Enter/Esc");
    let mut priority = Vec::new();
    let mut optional = Vec::new();
    for &pair in pairs {
        if is_priority(pair.0) {
            priority.push(pair);
        } else {
            optional.push(pair);
        }
    }

    let mut chosen_priority = Vec::new();
    for &pair in priority.iter().rev() {
        let mut candidate = vec![pair];
        candidate.extend_from_slice(&chosen_priority);
        if build_hint_line(&candidate, false, " ").width() <= budget {
            chosen_priority = candidate;
        }
    }

    let mut chosen_optional = Vec::new();
    for &pair in &optional {
        let mut candidate = chosen_optional.clone();
        candidate.push(pair);
        candidate.extend_from_slice(&chosen_priority);
        if build_hint_line(&candidate, false, " ").width() <= budget {
            chosen_optional.push(pair);
        }
    }

    chosen_optional.extend(chosen_priority);
    if chosen_optional.is_empty() {
        // Extreme narrow fallback: show at least the last hint truncated cleanly.
        let (k, l) = pairs[pairs.len() - 1];
        return Line::from(Span::styled(
            truncate_str(&format!("{k} {l}"), budget),
            Style::default().fg(SUBTLE),
        ));
    }
    build_hint_line(&chosen_optional, false, " ")
}

/// Computes a centered modal `Rect` that respects `preferred_w`/`preferred_h` on
/// large terminals while expanding cleanly to use available space on small ones.
pub fn modal_rect(preferred_w: u16, preferred_h: u16, area: Rect) -> Rect {
    let max_w = area.width.saturating_sub(2).max(1);
    let max_h = area.height.saturating_sub(2).max(1);
    let w = preferred_w.min(max_w);
    let h = preferred_h.min(max_h);
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

#[allow(dead_code)]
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

/// Truncates `s` to at most `max_chars` characters, appending `…` when clipped.
pub fn truncate_str(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Shortens the user's `$HOME` prefix to `~` so paths stay legible on narrow screens.
pub fn shorten_home(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        let home_str = home.to_string_lossy();
        let trimmed = home_str.trim_end_matches('/');
        if !trimmed.is_empty() {
            if path == trimmed {
                return "~".to_string();
            }
            if let Some(rest) = path.strip_prefix(trimmed) {
                if rest.starts_with('/') {
                    return format!("~{rest}");
                }
            }
        }
    }
    path.to_string()
}

/// Formats a service URL to fit inside `max_chars` while keeping the port visible
/// (preferring `http://127.0.0.1:8096` -> `127.0.0.1:8096` -> `:8096`).
pub fn compact_url(url: &str, max_chars: usize) -> String {
    if url.chars().count() <= max_chars {
        return url.to_string();
    }
    let stripped = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    if stripped.chars().count() <= max_chars {
        return stripped.to_string();
    }
    if let Some(port) = stripped
        .rsplit(':')
        .next()
        .and_then(|s| s.split('/').next())
        .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        let short_port = format!(":{port}");
        if short_port.chars().count() <= max_chars {
            return short_port;
        }
    }
    truncate_str(stripped, max_chars)
}

pub fn format_duration_short(secs: u64) -> String {
    if secs >= 86_400 {
        format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3600)
    } else if secs >= 3600 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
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
