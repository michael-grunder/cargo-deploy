use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use anyhow::{Result, ensure};

use crate::{
    cli::Cli,
    config::{self, Builder, Config},
    output,
    project::Project,
    remote,
};

#[derive(Debug)]
pub struct Destination {
    pub name: String,
    pub host: String,
    pub identity_file: Option<PathBuf>,
    pub directory: PathBuf,
}

#[derive(Debug)]
pub struct Job {
    pub name: String,
    pub builder: Builder,
    pub directory: PathBuf,
    pub destinations: Vec<Destination>,
}

#[derive(Debug)]
pub struct Plan {
    pub jobs: Vec<Job>,
    pub arguments: Vec<String>,
}

impl Plan {
    pub fn new(
        config: &Config,
        selected: &BTreeSet<String>,
        project: &Project,
        cli: &Cli,
    ) -> Result<Self> {
        let mut jobs: BTreeMap<String, Job> = BTreeMap::new();
        ensure!(!selected.is_empty(), "no deployment hosts selected");
        for name in selected {
            let host = &config.hosts[name];
            let builder = &config.builders[&host.builder];
            let job = jobs.entry(host.builder.clone()).or_insert_with(|| Job {
                name: host.builder.clone(),
                builder: builder.clone(),
                directory: builder
                    .build_dir
                    .as_ref()
                    .unwrap_or(&config.defaults.build_dir)
                    .join(format!(
                        "{}-{}",
                        project.id,
                        crate::project::project_id(std::path::Path::new(
                            &host.builder
                        ))
                    )),
                destinations: vec![],
            });
            let address = host.host.as_deref().unwrap_or(name).to_owned();
            let directory = host
                .install_dir
                .as_ref()
                .unwrap_or(&config.defaults.install_dir);
            let directory = if address == "local" {
                config::local_path(directory)?
            } else {
                directory.clone()
            };
            job.destinations.push(Destination {
                name: name.clone(),
                host: address,
                identity_file: host.identity_file.clone(),
                directory,
            });
        }
        Ok(Self {
            jobs: jobs.into_values().collect(),
            arguments: build_arguments(config, project, cli)?,
        })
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
                job.builder.host,
                job.builder.target.as_deref().unwrap_or("native")
            );
            if job.builder.host == "local" {
                println!(
                    "  Source: {} (local; no sync)",
                    project.root.display()
                );
                println!("  Cache: {}", project.target_dir.display());
            } else {
                println!(
                    "  Sync: {} -> {}:{}/source/",
                    project.root.display(),
                    job.builder.host,
                    job.directory.display()
                );
                println!("  Cache: {}/target/", job.directory.display());
            }
            println!(
                "  Build: {}",
                remote::words(&job.arguments(&self.arguments))
            );
            for host in &job.destinations {
                for bin in &project.bins {
                    println!(
                        "  Install {} ({}): {}",
                        host.name,
                        host.host,
                        host.directory.join(bin).display()
                    );
                }
            }
        }
    }
}

impl Job {
    pub fn arguments(&self, arguments: &[String]) -> Vec<String> {
        let mut command = self
            .builder
            .command
            .clone()
            .unwrap_or_else(|| vec!["cargo".into(), "build".into()]);
        command.extend_from_slice(arguments);
        if let Some(target) = &self.builder.target {
            command.extend(["--target".into(), target.clone()]);
        }
        command
    }
}

fn build_arguments(
    config: &Config,
    project: &Project,
    cli: &Cli,
) -> Result<Vec<String>> {
    let profile = cli.profile.as_ref().unwrap_or(&config.defaults.profile);
    config::validate_word(profile, "profile")?;
    let mut args = vec![
        "--profile".into(),
        profile.clone(),
        "--package".into(),
        format!("{}@{}", project.package.name, project.package.version),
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
        assert!(!plan.arguments.contains(&"--locked".into()));
        for option in [
            "--all-features",
            "--no-default-features",
            "one,two",
            "dev",
            "app",
        ] {
            assert!(plan.arguments.contains(&option.into()));
        }
        assert_eq!(
            &plan.jobs[0].arguments(&plan.arguments)[..2],
            &["cargo", "build"]
        );
        assert_eq!(
            plan.jobs[0].arguments(&plan.arguments).last().unwrap(),
            "same-target"
        );
    }
}
