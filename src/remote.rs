use std::{ffi::OsString, path::Path, process::Command};

use anyhow::{Context, Result, ensure};

use crate::{config, process};

pub const SSH_OPTIONS: &[&str] = &[
    "-oBatchMode=yes",
    "-oConnectTimeout=15",
    "-oServerAliveInterval=15",
    "-oServerAliveCountMax=3",
];

pub fn options(identity: Option<&Path>) -> Result<Vec<OsString>> {
    let mut options: Vec<_> = SSH_OPTIONS.iter().map(OsString::from).collect();
    if let Some(identity) = identity {
        let identity = config::local_path(identity)?;
        ensure!(
            identity.is_file(),
            "SSH identity file does not exist or is not a file: {}",
            identity.display()
        );
        options.push("-i".into());
        options.push(identity.into_os_string());
    }
    Ok(options)
}

pub fn rsync_shell(identity: Option<&Path>) -> Result<String> {
    let mut command = String::from("ssh");
    for argument in options(identity)? {
        command.push(' ');
        command.push_str(&quote(
            argument
                .to_str()
                .context("SSH arguments for rsync must be UTF-8")?,
        ));
    }
    Ok(command)
}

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
pub fn command(
    host: &str,
    identity: Option<&Path>,
    script: &str,
) -> Result<Command> {
    // Brackets are required by scp/rsync, but ssh expects a bare IPv6 address.
    let host = host.replace(['[', ']'], "");
    let mut command = Command::new("ssh");
    command
        .args(options(identity)?)
        .arg("--")
        .arg(host)
        .arg(format!("sh -c {}", quote(script)));
    Ok(command)
}

pub fn run(
    host: &str,
    identity: Option<&Path>,
    script: &str,
    verbose: bool,
) -> Result<String> {
    let result =
        process::output(&mut command(host, identity, script)?, verbose)
            .with_context(|| format!("SSH host {host}"))?;
    String::from_utf8(result.stdout).context("remote response is not UTF-8")
}

/// Add rustup's usual location without sourcing arbitrary interactive scripts.
pub const CARGO_PATH: &str = "PATH=\"${CARGO_HOME:-$HOME/.cargo}/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\"; export PATH;";

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn rsync_passes_identity_paths_as_one_literal_argument() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let directory = tempfile::tempdir().unwrap();
        let identity = directory.path().join("identity ' \" $; file");
        let capture = directory.path().join("arguments");
        let ssh = directory.path().join("ssh");
        fs::write(&identity, "test fixture").unwrap();
        fs::write(
            &ssh,
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$CAPTURE\"\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let paths = std::iter::once(directory.path().to_path_buf())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))
            .collect::<Vec<_>>();
        let output = Command::new("rsync")
            .args(["-e", &rsync_shell(Some(&identity)).unwrap(), "--"])
            .arg(&identity)
            .arg("unused:/destination")
            .env("PATH", std::env::join_paths(paths).unwrap())
            .env("CAPTURE", &capture)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let captured = fs::read(&capture).unwrap();
        let arguments: Vec<_> = captured.split(|byte| *byte == 0).collect();
        let index = arguments.iter().position(|arg| *arg == b"-i").unwrap();
        assert_eq!(
            arguments[index + 1],
            identity.as_os_str().as_encoded_bytes()
        );
    }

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
