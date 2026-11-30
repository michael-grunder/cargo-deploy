#![warn(clippy::all, clippy::nursery, clippy::pedantic)]

mod add;
mod artifact;
mod check;
mod clean;
mod cli;
mod completions;
mod config;
mod deploy;
mod install;
mod list;
mod output;
mod plan;
mod process;
mod progress;
mod project;
mod remote;
mod remote_lock;
mod source;

use std::path::PathBuf;

use anyhow::Result;

use cli::{Action, Cli};
use config::Config;

fn run() -> Result<()> {
    let cli = cli::parse();
    match &cli.action {
        // Completion runs on every Tab press and never reads configuration
        // or a project, so it is dispatched before anything else.
        Some(Action::Completions { shell }) => completions::script(*shell),
        Some(Action::Complete {
            quoted,
            index,
            words,
        }) => completions::complete(*index, words, *quoted),
        Some(Action::Add(options)) => {
            add::run(options, &config_path(&cli)?, cli.verbose)
        }
        Some(Action::AddLocal(options)) => {
            add::run_local(options, &config_path(&cli)?, cli.verbose)
        }
        Some(Action::List) => {
            list::run(&read_config(&cli, Missing::Empty)?);
            Ok(())
        }
        Some(Action::Clean(options)) => clean::run(
            options,
            &read_config(&cli, Missing::Error)?,
            cli.verbose,
        ),
        None => deploy_or_inspect(&cli),
    }
}

/// How a nonexistent configuration file is treated.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Missing {
    /// Listing configuration reports an empty configuration instead.
    Empty,
    Error,
}

fn config_path(cli: &Cli) -> Result<PathBuf> {
    cli.config
        .as_ref()
        .map_or_else(config::default_path, |path| Ok(path.clone()))
}

fn read_config(cli: &Cli, missing: Missing) -> Result<Config> {
    let path = config_path(cli)?;
    match Config::read(&path) {
        Err(error) if missing == Missing::Empty && not_found(&error) => {
            Config::parse("", &path)
        }
        result => result,
    }
}

fn not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// Deployment and the inspection modes that share its selection options.
fn deploy_or_inspect(cli: &Cli) -> Result<()> {
    let listing = cli.list_hosts || cli.list_builders;
    let config = read_config(
        cli,
        if listing {
            Missing::Empty
        } else {
            Missing::Error
        },
    )?;
    // Selection is validated even when only listing configuration.
    let selected = config.select(&cli.host, &cli.group)?;
    if listing {
        list::selection(&config, cli.list_hosts, cli.list_builders);
        return Ok(());
    }
    if cli.check {
        return check::run(&config, &selected, cli.verbose);
    }
    let project = project::Project::discover(cli)?;
    let plan = plan::Plan::new(&config, &selected, &project, cli)?;
    // Discovered even for dry runs, which report ineligible sources.
    let sources = if plan.needs_sources() {
        Some(source::Sources::discover(&project)?)
    } else {
        None
    };
    if cli.dry_run {
        plan.print(&project);
        return Ok(());
    }
    deploy::execute(&plan, &project, sources.as_ref(), cli.verbose)
}

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            output::error(&format!("{error:#}"));
            std::process::ExitCode::FAILURE
        }
    }
}
