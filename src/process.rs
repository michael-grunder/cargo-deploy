use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader, Read},
    process::{Command, Output, Stdio},
    thread,
};

use anyhow::{Context, Result, ensure};

use crate::progress;

pub fn cargo() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| "cargo".into())
}

pub fn show(command: &Command, verbose: bool) {
    if verbose {
        eprintln!("RUN {command:?}");
    }
}

pub fn output(command: &mut Command, verbose: bool) -> Result<Output> {
    show(command, verbose);
    let result = command.stdin(Stdio::null()).output().with_context(|| {
        format!("start {}", command.get_program().display())
    })?;
    ensure!(
        result.status.success(),
        "{} exited with {}\n{}{}",
        command.get_program().display(),
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(result)
}

/// Drain both pipes concurrently, streaming stderr progress updates on both
/// `\r` and `\n` while retaining non-progress diagnostics for failed builds.
pub fn build_output(
    command: &mut Command,
    verbose: bool,
    mut on_stdout: impl FnMut(&str) -> Result<String>,
    on_stderr: impl FnMut(&str) + Send,
) -> Result<()> {
    show(command, verbose);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| {
            format!("start {}", command.get_program().display())
        })?;
    let stdout = child.stdout.take().context("missing build stdout")?;
    let stderr = child.stderr.take().context("missing build stderr")?;
    thread::scope(|scope| {
        let errors =
            scope.spawn(move || read_stderr(stderr, verbose, on_stderr));
        let mut parse_error = None;
        let mut diagnostics = String::new();
        for message in BufReader::new(stdout).lines() {
            match message {
                Ok(message) => match on_stdout(&message) {
                    Ok(rendered) => {
                        if verbose {
                            eprint!("{rendered}");
                        }
                        diagnostics.push_str(&rendered);
                    }
                    Err(error) => {
                        parse_error.get_or_insert(error);
                    }
                },
                Err(error) => {
                    parse_error.get_or_insert_with(|| error.into());
                    break;
                }
            }
        }
        let status = child.wait().context("wait for build")?;
        let stderr = errors
            .join()
            .map_err(|_| anyhow::anyhow!("stderr reader panicked"))??;
        ensure!(
            status.success(),
            "build exited with {status}\n{stderr}{diagnostics}"
        );
        if let Some(error) = parse_error {
            return Err(error.context("read build output"));
        }
        Ok(())
    })
}

/// Stream stderr records delimited by `\n` or `\r` without waiting past `\r`,
/// omitting ephemeral Cargo progress bars from the retained diagnostics.
fn read_stderr(
    mut reader: impl Read,
    verbose: bool,
    mut on_stderr: impl FnMut(&str),
) -> std::io::Result<String> {
    let mut saved = String::new();
    let mut current = Vec::new();
    let mut pending_cr: Option<String> = None;
    let mut after_cr = false;
    let mut chunk = [0u8; 4096];

    loop {
        let count = reader.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        for &byte in &chunk[..count] {
            if byte == b'\n' {
                if after_cr && current.is_empty() {
                    after_cr = false;
                    if let Some(line) = pending_cr.take() {
                        record_stderr_line(&mut saved, &line, verbose);
                    }
                } else {
                    after_cr = false;
                    pending_cr = None;
                    let text = String::from_utf8_lossy(&current);
                    on_stderr(&text);
                    record_stderr_line(&mut saved, &text, verbose);
                    current.clear();
                }
            } else if byte == b'\r' {
                let text = String::from_utf8_lossy(&current).into_owned();
                current.clear();
                after_cr = true;
                on_stderr(&text);
                pending_cr = (!progress::parse::is_transient_progress(&text))
                    .then_some(text);
            } else {
                if after_cr {
                    after_cr = false;
                    pending_cr = None;
                }
                current.push(byte);
            }
        }
    }

    if !current.is_empty() {
        let text = String::from_utf8_lossy(&current);
        on_stderr(&text);
        if !progress::parse::is_transient_progress(&text) {
            record_stderr_line(&mut saved, &text, verbose);
        }
    } else if let Some(line) = pending_cr.take() {
        record_stderr_line(&mut saved, &line, verbose);
    }

    Ok(saved)
}

fn record_stderr_line(saved: &mut String, line: &str, verbose: bool) {
    if verbose {
        eprintln!("{line}");
    }
    saved.push_str(line);
    saved.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_stderr_streams_progress_on_cr_and_omits_it_from_diagnostics() {
        let input = concat!(
            "   Compiling demo v0.1.0\n",
            "    Building [          ] 0/2: dep\r",
            "    Building [=====>    ] 1/2: demo\r",
            "error[E0308]: mismatched types\n",
            " --> src/main.rs:1:1\n",
        );
        let mut seen = Vec::new();
        let saved = read_stderr(input.as_bytes(), false, |line| {
            seen.push(line.to_owned());
        })
        .unwrap();
        assert_eq!(seen.len(), 5);
        assert!(seen[1].contains("0/2: dep"));
        assert!(seen[2].contains("1/2: demo"));
        assert_eq!(
            saved,
            "   Compiling demo v0.1.0\nerror[E0308]: mismatched types\n --> src/main.rs:1:1\n"
        );
    }

    #[test]
    fn read_stderr_preserves_crlf_and_blank_lines() {
        let input = "first line\r\n\r\nsecond line\r\nfinal without newline";
        let mut seen = Vec::new();
        let saved = read_stderr(input.as_bytes(), false, |line| {
            seen.push(line.to_owned());
        })
        .unwrap();
        assert_eq!(
            seen,
            ["first line", "", "second line", "final without newline"]
        );
        assert_eq!(saved, "first line\n\nsecond line\nfinal without newline\n");
    }
}
