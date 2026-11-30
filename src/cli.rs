use std::{ffi::OsString, path::PathBuf};

use clap::Parser;

// Independent CLI switches directly mirror the specified Cargo interface.
#[expect(clippy::struct_excessive_bools)]
#[derive(Debug, Parser)]
#[command(version, about, name = "cargo deploy")]
pub struct Cli {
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
    #[arg(long, value_name = "PATH")]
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
    #[arg(short, long)]
    pub verbose: bool,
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
