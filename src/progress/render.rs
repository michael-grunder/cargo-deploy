//! Rendering of the live terminal frame.
//!
//! Each destination occupies one line that is rewritten in place, so every
//! row must fit the terminal exactly: overflowing a line would wrap and
//! break the cursor arithmetic that redraws the frame.

use std::{
    fmt::Write as _,
    io::Write,
    time::{Duration, Instant},
};

use super::{CompileProgress, Phase, TargetRow, parse::strip_ansi};
use crate::output::{self, Style};

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
/// Columns reserved for the status symbol and verb, which are right aligned.
const STATUS_WIDTH: usize = 12;

pub(super) fn write_frame(
    rows: &[TargetRow],
    style: &Style,
    tick: usize,
    rendered_lines: &mut usize,
    last_body: &mut String,
    now: Instant,
) {
    let (width, _) = output::terminal_size();
    let body = format_body(rows, style, tick, width, now);
    if *rendered_lines == rows.len() && body == *last_body {
        return;
    }
    let mut frame = String::with_capacity(body.len() + 16);
    if *rendered_lines > 0 {
        let _ = write!(frame, "\r\x1b[{}A", *rendered_lines);
    }
    frame.push_str(&body);
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(frame.as_bytes());
    let _ = stdout.flush();
    *rendered_lines = rows.len();
    *last_body = body;
}

#[cfg(test)]
pub(super) fn format_frame(
    rows: &[TargetRow],
    style: &Style,
    tick: usize,
    previous_lines: usize,
    term_width: usize,
    now: Instant,
) -> String {
    let body = format_body(rows, style, tick, term_width, now);
    if previous_lines > 0 {
        format!("\r\x1b[{previous_lines}A{body}")
    } else {
        body
    }
}

fn format_body(
    rows: &[TargetRow],
    style: &Style,
    tick: usize,
    term_width: usize,
    now: Instant,
) -> String {
    // Stay one column shy of the terminal edge so no row triggers autowrap.
    let usable = term_width.saturating_sub(1).max(1);
    let max_name = rows
        .iter()
        .map(|row| display_width(&sanitize_inline(&row.name)))
        .max()
        .unwrap_or(0);
    let name_width = max_name.clamp(1, (usable / 3).max(8));

    let mut buffer = String::new();
    for row in rows {
        let line = format_row(row, style, tick, name_width, usable, now);
        buffer.push('\r');
        buffer.push_str(&line);
        buffer.push_str("\x1b[K\n");
    }
    buffer
}

fn format_row(
    row: &TargetRow,
    style: &Style,
    tick: usize,
    name_width: usize,
    usable: usize,
    now: Instant,
) -> String {
    let spinner = SPINNER[tick % SPINNER.len()];
    let (symbol, verb, color) = phase_status(&row.phase, spinner);
    let plain_status = format!("{symbol} {verb}");
    let status_pad = STATUS_WIDTH.saturating_sub(2 + verb.len());
    let elapsed_text = format_duration(row.elapsed(now));
    let safe_name = sanitize_inline(&row.name);

    // Extremely narrow terminals drop secondary columns so the line never wraps.
    let min_left = STATUS_WIDTH + 2 + name_width;
    if usable < min_left {
        let compact = format!("{plain_status} {safe_name}");
        return style.paint(&truncate_to_width(&compact, usable), color);
    }

    let status_col = format!(
        "{}{}",
        " ".repeat(status_pad),
        style.paint(&plain_status, color)
    );
    let padded_name = pad_to_width(&safe_name, name_width);
    let name_col = style.paint(&padded_name, "1");

    let right_width = 2 + elapsed_text.len();
    let base_width = min_left;
    if usable <= base_width + 2 {
        return format!("{status_col}  {name_col}");
    }

    let show_elapsed = usable >= base_width + right_width + 2;
    let detail_budget = if show_elapsed {
        usable.saturating_sub(base_width + 2 + right_width)
    } else {
        usable.saturating_sub(base_width + 2)
    };

    let detail_col = format_detail(row, style, detail_budget);
    let mut line = format!("{status_col}  {name_col}");
    if !detail_col.is_empty() {
        line.push_str("  ");
        line.push_str(&detail_col);
    }
    if show_elapsed {
        line.push_str("  ");
        line.push_str(&style.paint(&elapsed_text, "2"));
    }
    line
}

const fn phase_status(
    phase: &Phase,
    spinner: char,
) -> (char, &'static str, &'static str) {
    match phase {
        Phase::Waiting(_) | Phase::QueuedInstall => ('○', "Waiting", "2"),
        Phase::Connecting { .. } => (spinner, "Connecting", "36"),
        Phase::LockingLocal => (spinner, "Locking", "36"),
        Phase::Syncing { .. } => (spinner, "Syncing", "1;36"),
        Phase::Building(_) => (spinner, "Building", "1;36"),
        Phase::Retrieving { .. } => (spinner, "Retrieving", "1;36"),
        Phase::Staging { .. } => (spinner, "Staging", "1;36"),
        Phase::Installing { .. } => (spinner, "Installing", "1;35"),
        Phase::Deployed { .. } => ('✓', "Deployed", "1;32"),
        Phase::Skipped { .. } => ('↷', "Skipped", "1;33"),
        Phase::Failed { .. } => ('✗', "Failed", "1;31"),
    }
}

fn format_detail(row: &TargetRow, style: &Style, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    match &row.phase {
        Phase::Waiting(Some(builder)) => style.paint(
            &truncate_to_width(
                &format!("waiting on {}", sanitize_inline(builder)),
                budget,
            ),
            "2",
        ),
        Phase::Waiting(None) => {
            style.paint(&truncate_to_width("waiting", budget), "2")
        }
        Phase::QueuedInstall => {
            style.paint(&truncate_to_width("queued for install", budget), "2")
        }
        Phase::Connecting { host } => {
            let text = if row.name == *host {
                "acquiring workspace lock".to_owned()
            } else {
                format!("connecting to {}", sanitize_inline(host))
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::LockingLocal => style.paint(
            &truncate_to_width("acquiring local build lock", budget),
            "2",
        ),
        Phase::Syncing { host } => {
            let text = if row.name == *host {
                "transferring workspace".to_owned()
            } else {
                format!("transferring workspace to {}", sanitize_inline(host))
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::Building(progress) => {
            format_compile_progress(row, progress, style, budget)
        }
        Phase::Retrieving {
            binary,
            index,
            total,
            host,
        } => {
            let binary = sanitize_inline(binary);
            let mut text = if *total > 1 {
                format!("fetching {binary} ({index}/{total})")
            } else {
                format!("fetching {binary}")
            };
            if row.name != *host {
                let _ = write!(text, " from {}", sanitize_inline(host));
            }
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::Staging {
            binary,
            index,
            total,
        } => {
            let binary = sanitize_inline(binary);
            let text = if *total > 1 {
                format!("staging {binary} ({index}/{total})")
            } else {
                format!("staging {binary}")
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::Installing { path, index, total } => {
            let path = sanitize_inline(path);
            let text = if *total > 1 {
                format!("{path} ({index}/{total})")
            } else {
                path
            };
            truncate_to_width(&text, budget)
        }
        Phase::Deployed { detail, .. } => {
            truncate_to_width(&sanitize_inline(detail), budget)
        }
        Phase::Skipped { reason, .. } => style
            .paint(&truncate_to_width(&sanitize_inline(reason), budget), "2"),
        Phase::Failed { reason, .. } => {
            truncate_to_width(&sanitize_inline(reason), budget)
        }
    }
}

fn format_compile_progress(
    row: &TargetRow,
    progress: &CompileProgress,
    style: &Style,
    budget: usize,
) -> String {
    match progress {
        CompileProgress::Starting => {
            let text = if row.name == row.builder {
                "starting build".to_owned()
            } else {
                format!("starting build on {}", sanitize_inline(&row.builder))
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        CompileProgress::Activity(text) => {
            style.paint(&truncate_to_width(&sanitize_inline(text), budget), "2")
        }
        CompileProgress::Artifacts { count, last } => {
            let text =
                format!("compiling {} ({count} built)", sanitize_inline(last));
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        CompileProgress::Percent { verb, percent } => {
            let label = format!("{percent}%");
            let suffix =
                (verb != "Building").then(|| verb.to_ascii_lowercase());
            format_bar_detail(
                usize::from(*percent),
                100,
                &label,
                suffix.as_deref(),
                style,
                budget,
            )
        }
        CompileProgress::Ratio {
            verb,
            done,
            total,
            active,
        } => {
            let count = format!("{done}/{total}");
            let suffix = active.as_deref().map(sanitize_inline).or_else(|| {
                (verb != "Building" && verb != "Checking")
                    .then(|| verb.to_ascii_lowercase())
            });
            format_bar_detail(
                *done,
                *total,
                &count,
                suffix.as_deref(),
                style,
                budget,
            )
        }
    }
}

fn format_bar_detail(
    done: usize,
    total: usize,
    count_label: &str,
    suffix: Option<&str>,
    style: &Style,
    budget: usize,
) -> String {
    let count_width = count_label.len();
    // Need at least `[========] ` (11 cols) + count to draw a readable bar.
    let min_for_bar = 11 + count_width;
    if budget < min_for_bar {
        let fallback = suffix.map_or_else(
            || count_label.to_owned(),
            |text| format!("{count_label}: {text}"),
        );
        return style.paint(&truncate_to_width(&fallback, budget), "1");
    }

    let max_bar = budget.saturating_sub(count_width + 3).min(24);
    let inner_width = (budget / 3).clamp(8, 24).min(max_bar);

    let bar = render_bar(done, total, inner_width, style);
    let mut output = format!("{bar} {}", style.paint(count_label, "1"));
    let used = inner_width + 2 + 1 + count_width;
    let remaining = budget.saturating_sub(used);

    if let Some(text) = suffix
        && remaining >= 4
    {
        let truncated = truncate_to_width(text, remaining - 2);
        output.push_str(&style.paint(&format!(": {truncated}"), "2"));
    }
    output
}

fn render_bar(
    done: usize,
    total: usize,
    inner_width: usize,
    style: &Style,
) -> String {
    let (equals, arrow, spaces) = bar_segments(done, total, inner_width);
    let mut bar = style.paint("[", "2");
    if equals > 0 {
        bar.push_str(&style.paint(&"=".repeat(equals), "32"));
    }
    if arrow {
        bar.push_str(&style.paint(">", "1;32"));
    }
    if spaces > 0 {
        bar.push_str(&" ".repeat(spaces));
    }
    bar.push_str(&style.paint("]", "2"));
    bar
}

fn bar_segments(
    done: usize,
    total: usize,
    inner_width: usize,
) -> (usize, bool, usize) {
    if total == 0 || inner_width == 0 || done == 0 {
        return (0, false, inner_width);
    }
    if done >= total {
        return (inner_width, false, 0);
    }
    let scaled = (done as u128 * inner_width as u128) / total as u128;
    let filled = usize::try_from(scaled)
        .unwrap_or(inner_width)
        .clamp(1, inner_width);
    (filled - 1, true, inner_width - filled)
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{:.1}s", duration.as_secs_f64())
    }
}

/// Collapse control characters and newlines so untrusted subprocess strings
/// cannot corrupt single-line terminal cursor positioning.
pub(super) fn sanitize_inline(text: &str) -> String {
    let stripped = strip_ansi(text);
    let mut out = String::with_capacity(stripped.len());
    let mut last_space = false;
    for character in stripped.chars() {
        if character.is_control() {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(character);
            last_space = character == ' ';
        }
    }
    out.trim_end().to_owned()
}

fn pad_to_width(text: &str, width: usize) -> String {
    let truncated = truncate_to_width(text, width);
    let current = display_width(&truncated);
    if current < width {
        format!("{truncated}{}", " ".repeat(width - current))
    } else {
        truncated
    }
}

fn truncate_to_width(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".into();
    }
    let target = max_width - 1;
    let mut used = 0;
    let mut result = String::new();
    for character in text.chars() {
        let width = char_width(character);
        if used + width > target {
            break;
        }
        result.push(character);
        used += width;
    }
    result.push('…');
    result
}

fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Conservative terminal cell width for printable characters so rows never
/// overflow the terminal edge and break ANSI cursor-up math.
const fn char_width(character: char) -> usize {
    let code = character as u32;
    if character.is_ascii() {
        return if character.is_control() { 0 } else { 1 };
    }
    if matches!(code, 0x0300..=0x036f | 0xfe00..=0xfe0f | 0x200b..=0x200f) {
        return 0;
    }
    if matches!(
        character,
        '⠋'
            ..='⠏'
                | '✓'
                | '✗'
                | '○'
                | '↷'
                | '…'
                | '▸'
                | '↻'
                | '◇'
                | '│'
                | '─'
    ) {
        return 1;
    }
    if matches!(
        code,
        0x1100..=0x115f
            | 0x2e80..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe10..=0xfe19
            | 0xfe30..=0xfe6f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1faff
    ) {
        return 2;
    }
    1
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;
    #[test]
    fn bar_segments_always_fill_exact_width() {
        for width in [1_usize, 8, 16, 24] {
            for total in [1_usize, 7, 100] {
                for done in [0, 1, total / 2, total.saturating_sub(1), total] {
                    let (eq, arrow, spaces) = bar_segments(done, total, width);
                    assert_eq!(eq + usize::from(arrow) + spaces, width);
                }
            }
        }
    }

    #[test]
    fn rendered_rows_never_exceed_terminal_width() {
        let now = Instant::now();
        let rows = vec![
            TargetRow {
                name: "hydra".into(),
                builder: "linux-x86".into(),
                started: now,
                phase: Phase::Building(CompileProgress::Ratio {
                    verb: "Building".into(),
                    done: 14,
                    total: 28,
                    active: Some(
                        "serde, tokio, clap_builder, proc-macro2(build.rs)"
                            .into(),
                    ),
                }),
            },
            TargetRow {
                name: "very-long-target-name-here".into(),
                builder: "linux-arm".into(),
                started: now,
                phase: Phase::Failed {
                    reason: "install failed: \x1b[31mcontrol\nnewline\tchars"
                        .into(),
                    elapsed: Duration::from_secs(65),
                },
            },
        ];
        for style in [
            Style::new(true, Some(OsStr::new("xterm-256color")), false),
            Style::new(true, Some(OsStr::new("xterm-256color")), true),
        ] {
            for width in [15, 30, 45, 80, 120] {
                let frame = format_frame(&rows, &style, 3, 2, width, now);
                assert!(frame.starts_with("\r\x1b[2A"));
                for line in frame.trim_start_matches("\r\x1b[2A").lines() {
                    let visible = strip_ansi(line.trim_start_matches('\r'));
                    assert!(
                        display_width(&visible) < width,
                        "width={width} visible={visible:?} cols={}",
                        display_width(&visible)
                    );
                    assert!(!visible.chars().any(char::is_control));
                }
            }
        }
    }

    #[test]
    fn frame_uses_ansi_colors_only_when_enabled() {
        let now = Instant::now();
        let rows = vec![TargetRow {
            name: "m4".into(),
            builder: "m4".into(),
            started: now,
            phase: Phase::Deployed {
                detail: "~/.local/bin/app".into(),
                elapsed: Duration::from_millis(2400),
            },
        }];
        let colored =
            Style::new(true, Some(OsStr::new("xterm-256color")), false);
        let frame = format_frame(&rows, &colored, 0, 0, 80, now);
        assert!(frame.contains("\x1b[1;32m✓ Deployed\x1b[0m"));
        assert!(frame.contains("2.4s"));

        let no_color =
            Style::new(true, Some(OsStr::new("xterm-256color")), true);
        let plain_frame = format_frame(&rows, &no_color, 0, 0, 80, now);
        assert!(plain_frame.contains("✓ Deployed"));
        assert!(!plain_frame.contains("\x1b[1;32m"));
    }
}
