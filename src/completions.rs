//! Shell adapters share Clap's parser and query configuration only on Tab.

use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use anyhow::{Result, ensure};
use clap::{Command, CommandFactory, ValueEnum};
use clap_complete::engine::{self, ArgValueCompleter, CompletionCandidate};

use crate::{cli::Cli, config::Config};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Shell {
    Bash,
    Zsh,
}

pub fn script(shell: Shell) -> Result<()> {
    let script = match shell {
        Shell::Bash => include_str!("completions/bash.sh"),
        Shell::Zsh => include_str!("completions/zsh.sh"),
    };
    io::stdout().lock().write_all(script.as_bytes())?;
    Ok(())
}

struct Context {
    path: Option<PathBuf>,
    config: OnceLock<Option<Config>>,
}

impl Context {
    fn config(&self) -> Option<&Config> {
        self.config
            .get_or_init(|| {
                // A missing/invalid configuration must not break interactive
                // completion of flags. Normal commands still report errors.
                let path = self
                    .path
                    .clone()
                    .or_else(|| crate::config::default_path().ok())?;
                Config::read(&path).ok()
            })
            .as_ref()
    }

    fn values(&self, kind: &str, current: &OsStr) -> Vec<CompletionCandidate> {
        let Some(current) = current.to_str() else {
            return Vec::new();
        };
        let Some(config) = self.config() else {
            return Vec::new();
        };
        let names: Vec<_> = match kind {
            "host" => config.hosts.keys().collect(),
            "group" => config.groups.keys().collect(),
            "builder" => config.builders.keys().collect(),
            _ => return Vec::new(),
        };
        names
            .into_iter()
            .filter(|name| name.starts_with(current))
            .map(CompletionCandidate::new)
            .collect()
    }
}

fn command(context: &Arc<Context>, mut command: Command) -> Command {
    let ids: Vec<_> = command
        .get_arguments()
        .map(|arg| arg.get_id().clone())
        .collect();
    for id in ids {
        let kind = match id.as_str() {
            "host" => "host",
            "group" => "group",
            "builder" => "builder",
            "ssh_hosts" => "ssh",
            "config" | "manifest_path" | "identity_file" => "file",
            "root" => "directory",
            _ => continue,
        };
        let context = Arc::clone(context);
        command = command.mut_arg(id, |arg| {
            arg.add(ArgValueCompleter::new(move |current: &OsStr| {
                match kind {
                    "ssh" | "file" | "directory" => {
                        // Let the shell handle quoting, path expansion, and
                        // its existing SSH configuration/known-host helpers.
                        vec![
                            CompletionCandidate::new(current)
                                .id(Some(kind.to_owned())),
                        ]
                    }
                    _ => context.values(kind, current),
                }
            }))
        });
    }
    command.mut_subcommands(|subcommand| self::command(context, subcommand))
}

fn candidates(
    index: usize,
    words: &[OsString],
) -> Result<Vec<CompletionCandidate>> {
    ensure!(index > 0 && index < words.len(), "invalid completion index");
    // Use the real parser, including global options and attached values,
    // rather than mistaking an option's value for a --config switch.
    let matches = Cli::command()
        .ignore_errors(true)
        .try_get_matches_from(&words[..index])?;
    let context = Arc::new(Context {
        path: matches.get_one::<PathBuf>("config").cloned(),
        config: OnceLock::new(),
    });
    let mut command = command(&context, Cli::command());
    Ok(engine::complete(&mut command, words.to_vec(), index, None)?)
}

/// Emit NUL-delimited kind/value pairs. Values are data, never shell code;
/// framing preserves whitespace and metacharacters without shell evaluation.
pub fn complete(index: usize, words: &[OsString], quoted: bool) -> Result<()> {
    let unquoted;
    let words = if quoted {
        unquoted = words.iter().map(|word| unquote(word)).collect::<Vec<_>>();
        &unquoted
    } else {
        words
    };
    let mut output = io::stdout().lock();
    for candidate in candidates(index, words)? {
        let kind = candidate.get_id().map_or("value", String::as_str);
        output.write_all(kind.as_bytes())?;
        output.write_all(b"\0")?;
        output.write_all(candidate.get_value().as_encoded_bytes())?;
        output.write_all(b"\0")?;
    }
    Ok(())
}

#[cfg(unix)]
fn unquote(word: &OsStr) -> OsString {
    use std::os::unix::ffi::OsStringExt;

    let bytes = word.as_encoded_bytes();
    if bytes.iter().any(|byte| b"'\"\\".contains(byte)) {
        // Bash retains shell quoting in COMP_WORDS. Parse it without eval or
        // expansion; tolerate an unfinished quote at the cursor. Never run
        // command substitutions while the user is editing a command line.
        for suffix in [b"".as_slice(), b"'", b"\""] {
            if let Some(mut words) =
                shlex::bytes::split(&[bytes, suffix].concat())
                && words.len() == 1
            {
                return OsString::from_vec(words.remove(0));
            }
        }
    }
    word.to_owned()
}

#[cfg(not(unix))]
fn unquote(word: &OsStr) -> OsString {
    word.to_owned()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn bash_words_are_unquoted_without_expanding_shell_code() {
        for (input, expected) in [
            ("'config path'", "config path"),
            ("'config path", "config path"),
            ("\"config path", "config path"),
            (r"config\ path", "config path"),
            ("'$(touch PWNED)'", "$(touch PWNED)"),
            ("'$HOME'", "$HOME"),
        ] {
            assert_eq!(unquote(OsStr::new(input)), expected);
        }
        assert_eq!(
            unquote(OsStr::from_bytes(b"'path \xff'")),
            OsStr::from_bytes(b"path \xff")
        );
    }
}
