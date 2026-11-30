use std::{path::Path, process::Command};

use anyhow::{Context, Result, ensure};

use crate::process;

pub const SSH_OPTIONS: &[&str] = &[
    "-oBatchMode=yes",
    "-oConnectTimeout=15",
    "-oServerAliveInterval=15",
    "-oServerAliveCountMax=3",
];

/// A single POSIX shell word, including empty strings and embedded quotes.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

pub fn path(path: &Path) -> Result<String> {
    let value = path.to_str().context("remote paths must be UTF-8")?;
    ensure!(!value.contains('\0'), "NUL in remote path");
    if value == "~" {
        return Ok("\"$HOME\"".into());
    }
    if let Some(rest) = value.strip_prefix("~/") {
        return Ok(format!("\"$HOME\"/{}", quote(rest)));
    }
    // Prefix relative paths so commands never interpret them as options.
    Ok(quote(&if path.is_absolute() {
        value.to_owned()
    } else {
        format!("./{value}")
    }))
}

pub fn words(values: &[String]) -> String {
    values
        .iter()
        .map(|s| quote(s))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Force POSIX syntax even when the user's login shell is fish or csh.
pub fn command(host: &str, script: &str) -> Command {
    // Brackets are required by scp/rsync, but ssh expects a bare IPv6 address.
    let host = host.replace(['[', ']'], "");
    let mut command = Command::new("ssh");
    command
        .args(SSH_OPTIONS)
        .arg("--")
        .arg(host)
        .arg(format!("sh -c {}", quote(script)));
    command
}

pub fn run(host: &str, script: &str, verbose: bool) -> Result<String> {
    let result = process::output(&mut command(host, script), verbose)
        .with_context(|| format!("SSH host {host}"))?;
    String::from_utf8(result.stdout).context("remote response is not UTF-8")
}

/// Add rustup's usual location without sourcing arbitrary interactive scripts.
pub const CARGO_PATH: &str = "PATH=\"${CARGO_HOME:-$HOME/.cargo}/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; export PATH;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_words_round_trip() {
        for value in [
            "",
            "abc",
            "a b",
            "it's",
            "$(touch nope); *",
            "a\nb",
            "\"\\$`!",
        ] {
            let output = Command::new("sh")
                .args(["-c", &format!("printf %s {}", quote(value))])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, value.as_bytes());
        }
    }

    #[test]
    fn remote_home_is_expanded_only_by_remote_shell() {
        let expression = path(Path::new("~/weird ' $HOME;dir")).unwrap();
        let result = Command::new("sh")
            .env("HOME", "/remote home")
            .args(["-c", &format!("printf %s {expression}")])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(result.stdout).unwrap(),
            "/remote home/weird ' $HOME;dir"
        );
        assert_eq!(path(Path::new("-relative")).unwrap(), "'./-relative'");
    }
}
