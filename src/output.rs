use std::{env, ffi::OsStr, io::IsTerminal, sync::OnceLock};

#[derive(Clone, Copy)]
pub enum Status {
    Build,
    Built,
    Wait,
    Ok,
    Fail,
    Skip,
    Check,
    Added,
}

impl Status {
    const fn presentation(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Build => ("↻", "BUILD", "36"),
            Self::Built => ("✓", "BUILD", "32"),
            Self::Wait => ("○", "WAIT", "2"),
            Self::Ok => ("✓", "OK", "32"),
            Self::Fail => ("✗", "FAIL", "31"),
            Self::Skip => ("↷", "SKIP", "33"),
            Self::Check => ("◇", "CHECK", "36"),
            Self::Added => ("+", "ADDED", "32"),
        }
    }
}

pub struct Style {
    unicode: bool,
    color: bool,
}

impl Style {
    pub fn detect(terminal: bool) -> Self {
        Self::new(
            terminal,
            env::var_os("TERM").as_deref(),
            env::var_os("NO_COLOR").is_some(),
        )
    }

    pub fn new(terminal: bool, term: Option<&OsStr>, no_color: bool) -> Self {
        let supported = terminal && term != Some(OsStr::new("dumb"));
        Self {
            unicode: supported,
            color: supported && !no_color,
        }
    }

    pub const fn supports_interactive(&self) -> bool {
        self.unicode
    }

    pub fn paint(&self, text: &str, color: &str) -> String {
        if self.color {
            format!("\x1b[{color}m{text}\x1b[0m")
        } else {
            text.into()
        }
    }

    fn heading(&self, title: &str) -> String {
        let prefix = if self.unicode { "▸ " } else { "" };
        self.paint(&format!("{prefix}{title}"), "1;36")
    }

    fn status(&self, status: Status, name: &str, detail: &str) -> String {
        let (symbol, label, color) = status.presentation();
        let prefix = if self.unicode {
            format!("{symbol} ")
        } else {
            String::new()
        };
        let label = self.paint(&format!("{prefix}{label:<6}"), color);
        let name = self.paint(&format!("{name:<16}"), "1");
        format!("{label} {name} {detail}")
    }

    fn diagnostic(
        &self,
        label: &str,
        symbol: &str,
        color: &str,
        message: &str,
    ) -> String {
        let prefix = if self.unicode {
            format!("{symbol} {label}:")
        } else {
            format!("{label}:")
        };
        format!("{} {message}", self.paint(&prefix, color))
    }

    fn table<const N: usize>(
        &self,
        headers: [&str; N],
        rows: &[[String; N]],
    ) -> String {
        let widths: [usize; N] = std::array::from_fn(|column| {
            rows.iter()
                .map(|row| row[column].chars().count())
                .chain(std::iter::once(headers[column].chars().count()))
                .max()
                .unwrap_or(0)
        });
        let separator = if self.unicode { " │ " } else { "  " };
        let rule = if self.unicode { "─" } else { "-" };
        let row = |cells: &[String; N]| {
            cells
                .iter()
                .zip(widths)
                .enumerate()
                .map(|(column, (cell, width))| {
                    if column + 1 == N {
                        cell.clone()
                    } else {
                        format!("{cell:<width$}")
                    }
                })
                .collect::<Vec<_>>()
                .join(separator)
        };
        let mut lines = vec![
            self.paint(&row(&headers.map(str::to_owned)), "1"),
            self.paint(&row(&widths.map(|width| rule.repeat(width))), "2"),
        ];
        lines.extend(rows.iter().map(row));
        lines.join("\n")
    }
}

pub fn terminal_size() -> (usize, Option<usize>) {
    let (cols, rows) = platform_terminal_size();
    let width = cols.or_else(|| env_usize("COLUMNS")).unwrap_or(80);
    let height = rows.or_else(|| env_usize("LINES"));
    (width, height)
}

fn env_usize(name: &str) -> Option<usize> {
    env::var(name)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value > 0)
}

#[cfg(unix)]
fn platform_terminal_size() -> (Option<usize>, Option<usize>) {
    let mut size: libc::winsize = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: `STDOUT_FILENO` is a valid file descriptor constant,
    // `TIOCGWINSZ` expects a writable pointer to `libc::winsize`, and
    // `size` is an initialized stack-local `winsize`.
    let rc = unsafe {
        libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut size)
    };
    if rc != 0 {
        return (None, None);
    }
    let cols = (size.ws_col > 0).then(|| usize::from(size.ws_col));
    let rows = (size.ws_row > 0).then(|| usize::from(size.ws_row));
    (cols, rows)
}

#[cfg(not(unix))]
fn platform_terminal_size() -> (Option<usize>, Option<usize>) {
    (None, None)
}

/// Terminal capabilities cannot change during one invocation, so detect them
/// once instead of inspecting the environment for every printed record.
pub fn stdout_style() -> &'static Style {
    static STYLE: OnceLock<Style> = OnceLock::new();
    STYLE.get_or_init(|| Style::detect(std::io::stdout().is_terminal()))
}

fn stderr_style() -> &'static Style {
    static STYLE: OnceLock<Style> = OnceLock::new();
    STYLE.get_or_init(|| Style::detect(std::io::stderr().is_terminal()))
}

pub fn heading(title: &str) {
    println!("{}", stdout_style().heading(title));
}

pub fn status(status: Status, name: &str, detail: &str) {
    // Emit each complete record with one stdout lock, including from workers.
    println!("{}", stdout_style().status(status, name, detail));
}

pub fn table<const N: usize>(headers: [&str; N], rows: &[[String; N]]) {
    println!("{}", stdout_style().table(headers, rows));
}

pub fn error(message: &str) {
    eprintln!("{}", stderr_style().diagnostic("error", "✗", "31", message));
}

pub fn notice(message: &str) {
    println!("{}", stdout_style().paint(message, "33"));
}

pub fn warning(message: &str) {
    eprintln!(
        "{}",
        stderr_style().diagnostic("warning", "!", "33", message)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_statuses_include_symbols_labels_and_color() {
        let style = Style::new(true, Some(OsStr::new("xterm-256color")), false);
        let output = style.status(Status::Ok, "m4", "installed");
        assert!(output.contains("\x1b[32m✓ OK"));
        assert!(output.contains("m4"));
        assert!(
            style
                .status(Status::Fail, "pi5", "failed")
                .contains("✗ FAIL")
        );
        assert!(style.heading("Targets").contains("▸ Targets"));
    }

    #[test]
    fn no_color_removes_ansi_but_keeps_terminal_symbols() {
        let style = Style::new(true, None, true);
        let output = style.status(Status::Skip, "m4", "builder failed");
        assert!(output.starts_with("↷ SKIP"));
        assert!(!output.contains('\x1b'));
        assert!(!style.heading("Targets").contains('\x1b'));
    }

    #[test]
    fn pipes_and_dumb_terminals_use_plain_output() {
        for style in [
            Style::new(false, None, false),
            Style::new(true, Some(OsStr::new("dumb")), false),
        ] {
            let output = style.status(Status::Build, "builder", "starting");
            assert!(output.is_ascii());
            assert!(!output.contains('\x1b'));
            assert!(output.starts_with("BUILD "));
            assert_eq!(
                style.diagnostic("error", "✗", "31", "failed"),
                "error: failed"
            );
            let table = style.table(
                ["TARGET", "HOST"],
                &[
                    ["long-name".into(), "m4".into()],
                    ["pi".into(), "pi5".into()],
                ],
            );
            assert!(table.is_ascii());
            assert!(table.contains("long-name  m4\npi         pi5"));
        }
    }
}
