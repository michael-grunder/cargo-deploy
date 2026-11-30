use std::{
    env,
    ffi::OsString,
    io::{BufRead, BufReader},
    process::{Command, Output, Stdio},
    thread,
};

use anyhow::{Context, Result, ensure};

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

/// Drain both pipes concurrently, retaining diagnostics for failed builds.
pub fn build_output(
    command: &mut Command,
    verbose: bool,
    mut line: impl FnMut(&str) -> Result<String>,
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
        let errors = scope.spawn(move || -> std::io::Result<String> {
            let mut saved = String::new();
            for line in BufReader::new(stderr).lines() {
                let line = line?;
                if verbose {
                    eprintln!("{line}");
                }
                saved.push_str(&line);
                saved.push('\n');
            }
            Ok(saved)
        });
        let mut parse_error = None;
        let mut diagnostics = String::new();
        for message in BufReader::new(stdout).lines() {
            match message {
                Ok(message) => match line(&message) {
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
