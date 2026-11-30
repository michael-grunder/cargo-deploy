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

use anyhow::Result;

fn run() -> Result<()> {
    let cli = cli::parse();
    match &cli.action {
        Some(cli::Action::Completions { shell }) => {
            return completions::script(*shell);
        }
        Some(cli::Action::Complete {
            quoted,
            index,
            words,
        }) => {
            return completions::complete(*index, words, *quoted);
        }
        Some(
            cli::Action::Add(_)
            | cli::Action::AddLocal(_)
            | cli::Action::List
            | cli::Action::Clean(_),
        )
        | None => {}
    }
    let path = match &cli.config {
        Some(path) => path.clone(),
        None => config::default_path()?,
    };
    if let Some(cli::Action::Add(options)) = &cli.action {
        return add::run(options, &path, cli.verbose);
    }
    if let Some(cli::Action::AddLocal(options)) = &cli.action {
        return add::run_local(options, &path, cli.verbose);
    }
    let listing = matches!(cli.action, Some(cli::Action::List))
        || cli.list_hosts
        || cli.list_builders;
    let config = match config::Config::read(&path) {
        Ok(config) => config,
        Err(error)
            if listing
                && error.downcast_ref::<std::io::Error>().is_some_and(
                    |error| error.kind() == std::io::ErrorKind::NotFound,
                ) =>
        {
            config::Config::parse("", &path)?
        }
        Err(error) => return Err(error),
    };
    if let Some(cli::Action::Clean(options)) = &cli.action {
        return clean::run(options, &config, cli.verbose);
    }
    if matches!(cli.action, Some(cli::Action::List)) {
        list::run(&config);
        return Ok(());
    }
    // Selection is validated even when only listing configuration.
    let selected = config.select(&cli.host, &cli.group)?;
    if cli.list_hosts || cli.list_builders {
        if config.hosts.is_empty() && config.builders.is_empty() {
            list::empty();
            return Ok(());
        }
        if cli.list_hosts {
            list::hosts(&config);
        }
        if cli.list_builders {
            list::builders(&config);
        }
        return Ok(());
    }
    if cli.check {
        return check::run(&config, &selected, cli.verbose);
    }
    let project = project::Project::discover(&cli)?;
    let plan = plan::Plan::new(&config, &selected, &project, &cli)?;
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
