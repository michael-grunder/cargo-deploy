#![warn(clippy::all, clippy::nursery, clippy::pedantic)]

mod add;
mod artifact;
mod check;
mod cli;
mod config;
mod deploy;
mod install;
mod list;
mod output;
mod plan;
mod process;
mod project;
mod remote;
mod source;

use anyhow::Result;

fn run() -> Result<()> {
    let cli = cli::parse();
    let path = match &cli.config {
        Some(path) => path.clone(),
        None => config::default_path()?,
    };
    if let Some(cli::Action::Add(options)) = &cli.action {
        return add::run(options, &path, cli.verbose);
    }
    let config = config::Config::read(&path)?;
    if matches!(cli.action, Some(cli::Action::List)) {
        list::run(&config);
        return Ok(());
    }
    let selected = config.select(&cli.host, &cli.group)?;
    if cli.list_hosts {
        for (name, host) in &config.hosts {
            println!(
                "{name:<16} builder={:<16} host={}",
                host.builder,
                host.host.as_deref().unwrap_or(name)
            );
        }
    }
    if cli.list_builders {
        for (name, builder) in &config.builders {
            println!(
                "{name:<16} host={:<16} target={}",
                builder.host,
                builder.target.as_deref().unwrap_or("native")
            );
        }
    }
    if cli.list_hosts || cli.list_builders {
        return Ok(());
    }
    if cli.check {
        return check::run(&config, &selected, cli.verbose);
    }
    let project = project::Project::discover(&cli)?;
    let plan = plan::Plan::new(&config, &selected, &project, &cli)?;
    let sources = if plan.jobs.iter().any(|job| job.builder.host != "local") {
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
