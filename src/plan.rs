use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};

use crate::{
    cli::Cli,
    config::{self, Config},
    install, output,
    project::{Project, project_id},
    remote::{self, Location},
};

#[derive(Debug)]
pub struct Destination {
    pub name: String,
    pub location: Location,
    /// Already expanded for local destinations; remote destinations keep `~`
    /// for expansion by the remote shell.
    /// None selects the destination's existing Cargo bin directory or fallback.
    pub directory: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Build,
    CargoInstall,
}

/// One build on one builder, shared by every destination assigned to it.
#[derive(Debug)]
pub struct Job {
    pub name: String,
    pub operation: Operation,
    pub location: Location,
    pub target: Option<String>,
    /// The complete build command line, including deployment arguments.
    pub command: Vec<String>,
    /// The persistent workspace on a remote builder; unused for local builds,
    /// which reuse the project's own target directory.
    pub directory: PathBuf,
    pub destinations: Vec<Destination>,
}

#[derive(Debug)]
pub struct Plan {
    pub jobs: Vec<Job>,
}

impl Plan {
    pub fn new(
        config: &Config,
        selected: &BTreeSet<String>,
        project: &Project,
        cli: &Cli,
    ) -> Result<Self> {
        ensure!(!selected.is_empty(), "no deployment hosts selected");
        let arguments = build_arguments(config, project, cli)?;
        let mut jobs: BTreeMap<&str, Job> = BTreeMap::new();
        for name in selected {
            let host = &config.hosts[name];
            let job = jobs.entry(&host.builder).or_insert_with(|| {
                let builder = &config.builders[&host.builder];
                let mut command = builder.command();
                command.extend_from_slice(&arguments);
                if let Some(target) = &builder.target {
                    command.extend(["--target".into(), target.clone()]);
                }
                let directory =
                    builder_directory(config, &host.builder, &project.id);
                Job {
                    name: host.builder.clone(),
                    operation: Operation::Build,
                    location: builder.location(),
                    target: builder.target.clone(),
                    command,
                    directory,
                    destinations: vec![],
                }
            });
            let location = host.location(name);
            let directory = host.install_dir(&config.defaults);
            let directory = match location {
                Location::Local => Some(install::local_directory(directory)?),
                Location::Remote(_) => directory.map(Path::to_path_buf),
            };
            job.destinations.push(Destination {
                name: name.clone(),
                location,
                directory,
            });
        }
        if config.local.enabled
            && let Some(job) = jobs.get_mut("local")
        {
            job.operation = Operation::CargoInstall;
            let package_dir = project
                .manifest
                .parent()
                .context("package manifest has no parent directory")?;
            let root =
                std::path::absolute(config::local_path(&config.local.root)?)?;
            job.command = vec![
                "cargo".into(),
                "install".into(),
                "--path".into(),
                package_dir
                    .to_str()
                    .context("package path must be UTF-8")?
                    .into(),
                "--root".into(),
                root.to_str().context("local root must be UTF-8")?.into(),
            ];
            job.command.extend(cargo_arguments(config, project, cli)?);
            job.destinations[0].directory = Some(root.join("bin"));
        }
        Ok(Self {
            jobs: jobs.into_values().collect(),
        })
    }

    pub fn needs_sources(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| matches!(job.location, Location::Remote(_)))
    }

    pub fn print(&self, project: &Project) {
        output::heading("Deployment plan");
        println!("Project: {}", project.root.display());
        println!(
            "Package: {} v{}",
            project.package.name, project.package.version
        );
        println!("Manifest: {}", project.manifest.display());
        println!("Binaries: {}", project.bins.join(", "));
        for job in &self.jobs {
            println!(
                "Builder {}: {} (target: {})",
                job.name,
                job.location,
                job.target.as_deref().unwrap_or("native")
            );
            match &job.location {
                Location::Local => {
                    println!(
                        "  Source: {} (local; no sync)",
                        project.root.display()
                    );
                    println!("  Cache: {}", project.target_dir.display());
                }
                Location::Remote(remote) => {
                    println!(
                        "  Sync: {} -> {}:{}/source/",
                        project.root.display(),
                        remote.host,
                        job.directory.display()
                    );
                    println!("  Cache: {}/target/", job.directory.display());
                }
            }
            println!("  Build: {}", remote::words(&job.command));
            for destination in &job.destinations {
                for bin in &project.bins {
                    println!(
                        "  Install {} ({}): {}",
                        destination.name,
                        destination.location,
                        destination.directory.as_ref().map_or_else(
                            || format!(
                                "{} / {bin}",
                                install::directory_label(None)
                            ),
                            |path| path.join(bin).display().to_string(),
                        )
                    );
                }
            }
        }
    }
}

pub fn builder_directory(config: &Config, name: &str, id: &str) -> PathBuf {
    // Keep deployment and cleanup on the same shell-safe cache layout.
    // v2 isolates OS locks from older clients using the mkdir lock protocol.
    config.builders[name]
        .build_dir(&config.defaults)
        .join(format!("v2-{id}-{}", project_id(Path::new(name))))
}

fn build_arguments(
    config: &Config,
    project: &Project,
    cli: &Cli,
) -> Result<Vec<String>> {
    let mut args = cargo_arguments(config, project, cli)?;
    args.extend([
        "--package".into(),
        format!("{}@{}", project.package.name, project.package.version),
    ]);
    Ok(args)
}

fn cargo_arguments(
    config: &Config,
    project: &Project,
    cli: &Cli,
) -> Result<Vec<String>> {
    let profile = cli.profile.as_ref().unwrap_or(&config.defaults.profile);
    config::validate_word(profile, "profile")?;
    let mut args = vec![
        "--profile".into(),
        profile.clone(),
        "--message-format=json-render-diagnostics".into(),
    ];
    for bin in &project.bins {
        args.extend(["--bin".into(), bin.clone()]);
    }
    for features in &cli.features {
        args.extend(["--features".into(), features.clone()]);
    }
    if cli.all_features {
        args.push("--all-features".into());
    }
    if cli.no_default_features {
        args.push("--no-default-features".into());
    }
    if cli.locked || (config.defaults.locked && !cli.unlocked) {
        args.push("--locked".into());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn plans_one_job_per_builder_and_forwards_options() {
        let cli = Cli::parse_from([
            "exe",
            "--all-features",
            "--features",
            "one,two",
            "--no-default-features",
            "--unlocked",
            "--profile",
            "dev",
        ]);
        let metadata = cargo_metadata::MetadataCommand::new()
            .no_deps()
            .exec()
            .unwrap();
        let package = metadata.root_package().unwrap().clone();
        let project = Project {
            root: "/project".into(),
            manifest: "/project/Cargo.toml".into(),
            target_dir: "/project/target".into(),
            package,
            bins: vec!["app".into()],
            inputs: BTreeSet::new(),
            id: "project-123".into(),
        };
        let config: Config = toml::from_str("[builders.one]\nhost='local'\ntarget='same-target'\n[builders.two]\nhost='remote'\ntarget='same-target'\n[hosts.a]\nbuilder='one'\n[hosts.b]\nbuilder='one'\n[hosts.c]\nbuilder='two'").unwrap();
        let plan = Plan::new(
            &config,
            &config.select(&[], &[]).unwrap(),
            &project,
            &cli,
        )
        .unwrap();
        assert_eq!(plan.jobs.len(), 2);
        assert_eq!(plan.jobs[0].destinations.len(), 2);
        assert_eq!(plan.jobs[0].location, Location::Local);
        assert!(matches!(plan.jobs[1].location, Location::Remote(_)));
        assert_ne!(plan.jobs[0].directory, plan.jobs[1].directory);
        for job in &plan.jobs {
            assert!(!job.command.contains(&"--locked".into()));
            for option in [
                "--all-features",
                "--no-default-features",
                "one,two",
                "dev",
                "app",
            ] {
                assert!(job.command.contains(&option.into()));
            }
            assert_eq!(&job.command[..2], &["cargo", "build"]);
            assert_eq!(
                &job.command[job.command.len() - 2..],
                ["--target", "same-target"]
            );
        }
    }
}
