//! Parsing of Cargo's own progress output.
//!
//! Cargo writes its status lines and progress bars to stderr, redrawing them
//! with carriage returns and ANSI escapes. These helpers turn that stream
//! into structured updates and recognize the frames that must not be kept as
//! failure diagnostics.

use std::borrow::Cow;

/// Parsed live progress event from Cargo's stderr output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildUpdate {
    Ratio {
        verb: String,
        done: usize,
        total: usize,
        active: Option<String>,
    },
    Percent {
        verb: String,
        percent: u8,
    },
    Activity(String),
    Compiling(String),
    Finished,
}

/// Remove ANSI CSI, OSC, and simple escape sequences from a string.
pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    let mut clean_start = 0;
    while index < bytes.len() {
        if bytes[index] != 0x1b {
            index += 1;
            continue;
        }
        output.push_str(&text[clean_start..index]);
        index += 1;
        if index >= bytes.len() {
            clean_start = index;
            break;
        }
        match bytes[index] {
            b'[' => {
                index += 1;
                while index < bytes.len() {
                    let byte = bytes[index];
                    index += 1;
                    if (0x40..=0x7e).contains(&byte) {
                        break;
                    }
                }
            }
            b']' => {
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == 0x07 {
                        index += 1;
                        break;
                    }
                    if bytes[index] == 0x1b
                        && index + 1 < bytes.len()
                        && bytes[index + 1] == b'\\'
                    {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
            }
            _ => {
                index += 1;
            }
        }
        clean_start = index;
    }
    if clean_start < text.len() {
        output.push_str(&text[clean_start..]);
    }
    Cow::Owned(output)
}

/// Returns true when a carriage-return stderr line is an ephemeral Cargo
/// progress bar that should not pollute retained failure diagnostics.
pub fn is_transient_progress(line: &str) -> bool {
    let stripped = strip_ansi(line);
    parse_progress_bar(stripped.trim()).is_some()
}

/// Parse a Cargo stderr line (newline- or carriage-return-delimited) into a
/// structured progress update when recognized.
pub fn parse_cargo_stderr(line: &str) -> Option<BuildUpdate> {
    let stripped = strip_ansi(line);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(bar) = parse_progress_bar(trimmed) {
        return Some(bar);
    }
    if let Some(rest) = trimmed.strip_prefix("Compiling ") {
        let name = rest.split_whitespace().next()?;
        return Some(BuildUpdate::Compiling(name.to_owned()));
    }
    if trimmed.starts_with("Finished ") {
        return Some(BuildUpdate::Finished);
    }
    if let Some(rest) = trimmed.strip_prefix("Updating ") {
        return Some(BuildUpdate::Activity(format!("updating {rest}")));
    }
    if trimmed.starts_with("Locking ") {
        return Some(BuildUpdate::Activity("locking dependencies".into()));
    }
    if trimmed.starts_with("Downloading ") {
        return Some(BuildUpdate::Activity("downloading crates".into()));
    }
    if let Some(rest) = trimmed.strip_prefix("Downloaded ") {
        let name = rest.split_whitespace().next()?;
        return Some(BuildUpdate::Activity(format!("downloaded {name}")));
    }
    if let Some(rest) = trimmed.strip_prefix("Fetching ") {
        return Some(BuildUpdate::Activity(format!("fetching {rest}")));
    }
    if trimmed.starts_with("Blocking ") {
        return Some(BuildUpdate::Activity("waiting for cargo lock".into()));
    }
    None
}

fn parse_progress_bar(trimmed: &str) -> Option<BuildUpdate> {
    let (verb, after_open) = trimmed.split_once(" [")?;
    if verb.is_empty() || !verb.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    let (bar, after_close) = after_open.split_once(']')?;
    if bar.is_empty() || !bar.chars().all(is_bar_glyph) {
        return None;
    }
    let rest = after_close.trim();
    let (metric, active) = match rest.split_once(':') {
        Some((metric, active)) => (metric.trim(), Some(active.trim())),
        None => (rest, None),
    };
    if let Some((done, total)) = metric.split_once('/') {
        let done: usize = done.trim().parse().ok()?;
        let total: usize = total.trim().parse().ok()?;
        if total == 0 {
            return None;
        }
        return Some(BuildUpdate::Ratio {
            verb: verb.to_owned(),
            done: done.min(total),
            total,
            active: active.filter(|text| !text.is_empty()).map(str::to_owned),
        });
    }
    let token = metric.split_whitespace().next()?;
    let pct = token.strip_suffix('%')?;
    let whole = pct.split('.').next()?;
    let percent: u8 = whole.parse().ok()?;
    Some(BuildUpdate::Percent {
        verb: verb.to_owned(),
        percent: percent.min(100),
    })
}

const fn is_bar_glyph(character: char) -> bool {
    matches!(
        character,
        ' ' | '='
            | '>'
            | '#'
            | '-'
            | '─'
            | '━'
            | '█'
            | '▉'
            | '▊'
            | '▋'
            | '▌'
            | '▍'
            | '▎'
            | '▏'
            | '░'
            | '▒'
            | '▓'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_cargo_progress_ratios_and_active_crates() {
        assert_eq!(
            parse_cargo_stderr(
                "    Building [===>                ] 3/12: serde, tokio       "
            ),
            Some(BuildUpdate::Ratio {
                verb: "Building".into(),
                done: 3,
                total: 12,
                active: Some("serde, tokio".into()),
            })
        );
        assert_eq!(
            parse_cargo_stderr("    Building [            ] 0/1"),
            Some(BuildUpdate::Ratio {
                verb: "Building".into(),
                done: 0,
                total: 1,
                active: None,
            })
        );
        assert_eq!(
            parse_cargo_stderr(
                "\x1b[K\x1b[1m\x1b[96m    Building\x1b[0m [=====>   ] 4/7: demo(bin)   "
            ),
            Some(BuildUpdate::Ratio {
                verb: "Building".into(),
                done: 4,
                total: 7,
                active: Some("demo(bin)".into()),
            })
        );
    }

    #[test]
    fn parses_percentage_and_status_lines_without_matching_errors() {
        assert_eq!(
            parse_cargo_stderr("    Fetching [=====>      ] 42.75%"),
            Some(BuildUpdate::Percent {
                verb: "Fetching".into(),
                percent: 42,
            })
        );
        assert_eq!(
            parse_cargo_stderr("   Compiling demo v0.1.0 (/work/demo)"),
            Some(BuildUpdate::Compiling("demo".into()))
        );
        assert_eq!(
            parse_cargo_stderr(
                "    Finished `release` profile [optimized] target(s) in 1.2s"
            ),
            Some(BuildUpdate::Finished)
        );
        assert_eq!(
            parse_cargo_stderr(
                "    Blocking waiting for file lock on build directory"
            ),
            Some(BuildUpdate::Activity("waiting for cargo lock".into()))
        );
        assert_eq!(parse_cargo_stderr("error[E0308]: mismatched types"), None);
        assert!(!is_transient_progress("error[E0308]: mismatched types"));
        assert!(is_transient_progress(
            "    Building [===>     ] 1/5: demo(bin)"
        ));
    }

    #[test]
    fn strips_csi_and_osc_escape_sequences() {
        assert_eq!(
            strip_ansi("\x1b]9;4;1;50\x1b\\\x1b[1;96mBuilding\x1b[0m 1/2"),
            "Building 1/2"
        );
        assert_eq!(strip_ansi("\x1b]0;title\x07plain text"), "plain text");
    }
}
