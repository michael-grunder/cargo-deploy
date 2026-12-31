use std::{ffi::OsString, path::PathBuf};

use clap::{
    Args, CommandFactory, FromArgMatches, Parser, Subcommand,
    parser::ValueSource,
};

// Independent CLI switches directly mirror the specified Cargo interface.
#[expect(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
#[command(version, about, name = "cargo deploy")]
pub struct Cli {
    #[command(subcommand)]
    pub action: Option<Action>,
    /// Select a destination (repeatable).
    #[arg(long, value_name = "NAME")]
    pub host: Vec<String>,
    /// Select a group of destinations (repeatable).
    #[arg(long, value_name = "NAME")]
    pub group: Vec<String>,
    /// Select a workspace package by name or name@version.
    #[arg(short, long, value_name = "SPEC")]
    pub package: Option<String>,
    /// Select binary targets (repeatable).
    #[arg(long, value_name = "NAME")]
    pub bin: Vec<String>,
    /// Cargo features, separated by spaces or commas (repeatable).
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    #[arg(long)]
    pub all_features: bool,
    #[arg(long)]
    pub no_default_features: bool,
    /// Cargo build profile.
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long, conflicts_with = "unlocked")]
    pub locked: bool,
    #[arg(long)]
    pub unlocked: bool,
    #[arg(long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,
    /// Override the global configuration file.
    #[arg(long, value_name = "PATH", global = true)]
    pub config: Option<PathBuf>,
    /// Print the plan without building or connecting to hosts.
    #[arg(long, conflicts_with_all = ["check", "list_hosts", "list_builders"])]
    pub dry_run: bool,
    #[arg(long, conflicts_with = "check")]
    pub list_hosts: bool,
    #[arg(long, conflicts_with = "check")]
    pub list_builders: bool,
    /// Check connectivity and prerequisites without installing software.
    #[arg(long)]
    pub check: bool,
    /// Print commands and stream compiler diagnostics.
    #[arg(short, long, global = true)]
    pub verbose: bool,
}

#[derive(Debug, Subcommand)]
pub enum Action {
    /// Print a shell completion script to source at startup.
    Completions {
        #[arg(value_enum)]
        shell: crate::completions::Shell,
    },
    /// Internal shell completion protocol; never performs deployment work.
    #[command(hide = true)]
    Complete {
        #[arg(long)]
        quoted: bool,
        index: usize,
        #[arg(last = true, allow_hyphen_values = true)]
        words: Vec<OsString>,
    },
    /// Check SSH hosts and add them with one shared set of options.
    Add(Add),
    /// Enable Cargo-managed installation on this machine.
    AddLocal(AddLocal),
    /// List configured deployment targets without connecting to hosts.
    List,
    /// Remove build artifacts for the current workspace's selected builders.
    Clean(Clean),
}

#[derive(Debug, Args)]
pub struct Clean {
    /// Select a destination's builder (repeatable; defaults to all destinations).
    #[arg(long, value_name = "NAME")]
    pub host: Vec<String>,
    /// Select builders through a destination group (repeatable).
    #[arg(long, value_name = "NAME")]
    pub group: Vec<String>,
    #[arg(long, value_name = "PATH")]
    pub manifest_path: Option<PathBuf>,
    /// Print cache paths without deleting files or connecting to hosts.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct Add {
    /// SSH aliases or user@host; existing SSH configuration is used.
    #[arg(value_name = "SSH-HOST", required = true, num_args = 1..)]
    pub ssh_hosts: Vec<String>,
    /// Configuration name (one host only; defaults to SSH-HOST).
    #[arg(long)]
    pub name: Option<String>,
    /// Local SSH identity file; otherwise let SSH choose identities.
    #[arg(short = 'i', long, value_name = "PATH")]
    pub identity_file: Option<PathBuf>,
    /// Use an existing builder instead of creating a native builder.
    #[arg(long, value_name = "NAME")]
    pub builder: Option<String>,
    /// Replace existing destination and native-builder entries after probing.
    #[arg(long)]
    pub force: bool,
}

#[derive(Debug, Args)]
pub struct AddLocal {
    /// Cargo install root (defaults to the existing root or ~/.cargo).
    #[arg(long, value_name = "PATH")]
    pub root: Option<PathBuf>,
}

pub fn parse() -> Cli {
    let mut command = Cli::command();
    let matches = command
        .clone()
        .get_matches_from(normalize(std::env::args_os()));
    // Management commands accept only the shared options, so a deployment
    // flag beside a subcommand is reported rather than silently ignored.
    if matches.subcommand_name().is_some()
        && let Some(id) = deployment_option(&command, &matches)
    {
        command
            .error(
                clap::error::ErrorKind::ArgumentConflict,
                format!(
                    "deployment option {id:?} cannot be used with a subcommand"
                ),
            )
            .exit();
    }
    Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
}

/// The first non-global option the command line set, if any.
fn deployment_option(
    command: &clap::Command,
    matches: &clap::ArgMatches,
) -> Option<clap::Id> {
    command
        .get_arguments()
        .find(|argument| {
            !argument.is_global_set()
                && matches.value_source(argument.get_id().as_str())
                    == Some(ValueSource::CommandLine)
        })
        .map(|argument| argument.get_id().clone())
}

pub fn normalize(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args: Vec<_> = args.into_iter().collect();
    if args.get(1).is_some_and(|arg| arg == "deploy") {
        args.remove(1);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_only_the_subcommand_position() {
        let args = |values: &[&str]| {
            values.iter().map(OsString::from).collect::<Vec<_>>()
        };
        assert_eq!(
            normalize(args(&["exe", "deploy", "--host", "deploy"])),
            args(&["exe", "--host", "deploy"])
        );
        assert_eq!(
            normalize(args(&["exe", "--help"])),
            args(&["exe", "--help"])
        );
        assert!(
            Cli::try_parse_from(["exe", "--locked", "--unlocked"]).is_err()
        );
    }
}
