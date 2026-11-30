use std::{
    ffi::OsString,
    fmt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};

use crate::{config, process};

/// The configured host value that bypasses SSH entirely.
pub const LOCAL: &str = "local";

const SSH_OPTIONS: &[&str] = &[
    "-oBatchMode=yes",
    "-oConnectTimeout=15",
    "-oServerAliveInterval=15",
    "-oServerAliveCountMax=3",
];

/// Include Homebrew rustup as a fallback without changing toolchain precedence.
pub const CARGO_PATH: &str = "PATH=\"${CARGO_HOME:-$HOME/.cargo}/bin:$HOME/.local/bin:/opt/homebrew/bin:/usr/local/bin:$PATH:/opt/homebrew/opt/rustup/bin:/usr/local/opt/rustup/bin\"; export PATH;";

/// Where a builder runs or a destination installs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Local,
    Remote(Remote),
}

impl Location {
    /// Configuration validation rejects identity files for local hosts, so
    /// dropping one here never discards a user's setting.
    pub fn new(host: &str, identity_file: Option<&Path>) -> Self {
        if host == LOCAL {
            Self::Local
        } else {
            Self::Remote(Remote {
                host: host.to_owned(),
                identity_file: identity_file.map(Path::to_path_buf),
            })
        }
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => f.write_str(LOCAL),
            Self::Remote(remote) => f.write_str(&remote.host),
        }
    }
}

/// An SSH endpoint: a validated host plus an optional local identity file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Remote {
    pub host: String,
    pub identity_file: Option<PathBuf>,
}

impl Remote {
    /// Shared SSH options, also used for scp.
    pub fn options(&self) -> Result<Vec<OsString>> {
        let mut options: Vec<_> =
            SSH_OPTIONS.iter().map(OsString::from).collect();
        if let Some(identity) = &self.identity_file {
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

    /// The `rsync -e` value. rsync splits it into words itself, so every
    /// option is quoted for its tokenizer.
    pub fn rsync_shell(&self) -> Result<String> {
        let mut command = String::from("ssh");
        for argument in self.options()? {
            command.push(' ');
            command.push_str(&quote(
                argument
                    .to_str()
                    .context("SSH arguments for rsync must be UTF-8")?,
            ));
        }
        Ok(command)
    }

    /// Force POSIX syntax even when the user's login shell is fish or csh.
    pub fn command(&self, script: &str) -> Result<Command> {
        // Brackets are required by scp/rsync, but ssh expects a bare IPv6
        // address.
        let host = self.host.replace(['[', ']'], "");
        let mut command = Command::new("ssh");
        command
            .args(self.options()?)
            .arg("--")
            .arg(host)
            .arg(format!("sh -c {}", quote(script)));
        Ok(command)
    }

    /// Run a script and return its stdout.
    pub fn run(&self, script: &str, verbose: bool) -> Result<String> {
        let result = process::output(&mut self.command(script)?, verbose)
            .with_context(|| format!("SSH host {}", self.host))?;
        String::from_utf8(result.stdout).context("remote response is not UTF-8")
    }
}

/// A single POSIX shell word, including empty strings and embedded quotes.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// A shell expression for a remote path. `~` and `~/` expand against the
/// remote `$HOME`, never the local environment.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_path_keeps_existing_tools_ahead_of_homebrew_rustup() {
        for cargo_home in [None, Some(""), Some("/custom cargo ' $;home")] {
            let mut command = Command::new("/bin/sh");
            command
                .env("HOME", "/remote home")
                .env("PATH", "/existing tools:/usr/bin:/bin")
                .env_remove("CARGO_HOME");
            if let Some(home) = cargo_home {
                command.env("CARGO_HOME", home);
            }
            let output = command
                .args([
                    "-eu",
                    "-c",
                    &format!(
                        "{CARGO_PATH} exec /bin/sh -c 'printf %s \"$PATH\"'"
                    ),
                ])
                .output()
                .unwrap();
            assert!(output.status.success());
            let cargo_home = cargo_home
                .filter(|home| !home.is_empty())
                .unwrap_or("/remote home/.cargo");
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!(
                    "{cargo_home}/bin:/remote home/.local/bin:/opt/homebrew/bin:/usr/local/bin:/existing tools:/usr/bin:/bin:/opt/homebrew/opt/rustup/bin:/usr/local/opt/rustup/bin"
                )
            );
        }
    }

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
        let remote = Remote {
            host: "unused".into(),
            identity_file: Some(identity.clone()),
        };
        let output = Command::new("rsync")
            .args(["-e", &remote.rsync_shell().unwrap(), "--"])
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
    fn only_the_literal_local_host_is_local() {
        assert_eq!(Location::new(LOCAL, None), Location::Local);
        assert!(matches!(
            Location::new("localhost", None),
            Location::Remote(_)
        ));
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
