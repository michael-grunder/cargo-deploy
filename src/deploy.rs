use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Instant,
};

use anyhow::{Context, Result, ensure};

use crate::{
    artifact, install,
    output::{self, Status, status},
    plan::{Job, Plan},
    process,
    project::Project,
    remote,
    source::Sources,
};

#[derive(Default)]
struct Summary {
    builds_ok: usize,
    builds_failed: usize,
    installed: usize,
    failed: usize,
    skipped: usize,
}

pub fn execute(
    plan: &Plan,
    project: &Project,
    sources: Option<&Sources>,
    verbose: bool,
) -> Result<()> {
    let start = Instant::now();
    output::heading(&format!(
        "Deploying {} v{}",
        project.package.name, project.package.version
    ));
    let summaries = thread::scope(|scope| {
        // Joining lazily would serialize the builder jobs.
        #[expect(clippy::needless_collect)]
        let workers: Vec<_> = plan
            .jobs
            .iter()
            .map(|job| {
                scope.spawn(move || {
                    worker(job, &plan.arguments, project, sources, verbose)
                })
            })
            .collect();
        workers
            .into_iter()
            .zip(&plan.jobs)
            .map(|(worker, job)| {
                worker.join().unwrap_or_else(|_| {
                    status(Status::Fail, &job.name, "worker panicked");
                    Summary {
                        builds_failed: 1,
                        skipped: job.destinations.len(),
                        ..Summary::default()
                    }
                })
            })
            .collect::<Vec<_>>()
    });
    let mut total = Summary::default();
    for summary in summaries {
        total.builds_ok += summary.builds_ok;
        total.builds_failed += summary.builds_failed;
        total.installed += summary.installed;
        total.failed += summary.failed;
        total.skipped += summary.skipped;
    }
    output::heading(&format!(
        "Deployment summary ({:.1}s)",
        start.elapsed().as_secs_f64()
    ));
    status(
        if total.builds_failed == 0 {
            Status::Ok
        } else {
            Status::Fail
        },
        "Builds",
        &format!(
            "{} successful, {} failed",
            total.builds_ok, total.builds_failed
        ),
    );
    status(
        if total.failed == 0 && total.skipped == 0 {
            Status::Ok
        } else {
            Status::Fail
        },
        "Hosts",
        &format!(
            "{} successful, {} failed, {} skipped",
            total.installed, total.failed, total.skipped
        ),
    );
    ensure!(
        total.builds_failed == 0 && total.failed == 0 && total.skipped == 0,
        "deployment incomplete"
    );
    Ok(())
}

fn worker(
    job: &Job,
    arguments: &[String],
    project: &Project,
    sources: Option<&Sources>,
    verbose: bool,
) -> Summary {
    let start = Instant::now();
    status(
        Status::Build,
        &job.name,
        &format!("{}: starting", job.builder.host),
    );
    for destination in &job.destinations {
        status(Status::Wait, &destination.name, &job.name);
    }
    let result = prepare(job, arguments, project, sources, verbose);
    let (temporary, artifacts) = match result {
        Ok(result) => result,
        Err(error) => {
            status(Status::Fail, &job.name, &format!("{error:#}"));
            for destination in &job.destinations {
                status(Status::Skip, &destination.name, "builder failed");
            }
            return Summary {
                builds_failed: 1,
                skipped: job.destinations.len(),
                ..Summary::default()
            };
        }
    };
    status(
        Status::Built,
        &job.name,
        &format!("finished in {:.1}s", start.elapsed().as_secs_f64()),
    );
    let mut summary = Summary {
        builds_ok: 1,
        ..Summary::default()
    };
    // Limit installation fan-out while allowing every builder to make progress.
    for destinations in job.destinations.chunks(4) {
        thread::scope(|scope| {
            // Spawn the bounded batch before waiting for any installation.
            #[expect(clippy::needless_collect)]
            let workers: Vec<_> = destinations
                .iter()
                .map(|destination| {
                    let artifacts = &artifacts;
                    scope.spawn(move || -> Result<()> {
                        for (binary, source) in artifacts {
                            install::install(
                                destination,
                                binary,
                                source,
                                verbose,
                            )?;
                            status(
                                Status::Ok,
                                &destination.name,
                                &destination
                                    .directory
                                    .join(binary)
                                    .display()
                                    .to_string(),
                            );
                        }
                        Ok(())
                    })
                })
                .collect();
            for (worker, destination) in workers.into_iter().zip(destinations) {
                let result = worker.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("installation worker panicked"))
                });
                match result {
                    Ok(()) => summary.installed += 1,
                    Err(error) => {
                        summary.failed += 1;
                        status(
                            Status::Fail,
                            &destination.name,
                            &format!("{error:#}"),
                        );
                    }
                }
            }
        });
    }
    drop(temporary);
    summary
}

fn prepare(
    job: &Job,
    arguments: &[String],
    project: &Project,
    sources: Option<&Sources>,
    verbose: bool,
) -> Result<(tempfile::TempDir, BTreeMap<String, PathBuf>)> {
    let temporary = tempfile::Builder::new()
        .prefix(".cargo-deploy-")
        .tempdir()?;
    let mut command;
    let manifest;
    let local_lock;
    let remote_lock;
    if job.builder.host == "local" {
        local_lock = Some(lock_local(&project.target_dir)?);
        remote_lock = None;
        let args = job.arguments(arguments);
        let program = if args[0] == "cargo" {
            process::cargo()
        } else {
            args[0].clone().into()
        };
        command = Command::new(program);
        command
            .args(&args[1..])
            .current_dir(&project.root)
            .env("CARGO_TARGET_DIR", &project.target_dir);
        manifest = project.manifest.clone();
    } else {
        local_lock = None;
        let mut lock = RemoteLock::acquire(job, verbose)?;
        lock.operation = Some("sync-complete");
        sync(
            job,
            project,
            sources.context("missing source inventory")?,
            &lock.directory,
            verbose,
        )?;
        let source = lock.directory.join("source");
        manifest = source.join(project.manifest.strip_prefix(&project.root)?);
        let script = format!(
            "set -eu; {} cd {}; export CARGO_TARGET_DIR={}; set +e; {}; result=$?; : > ../lock/build-complete; exit \"$result\"",
            remote::CARGO_PATH,
            remote::path(&source)?,
            remote::path(&lock.directory.join("target"))?,
            remote::words(&job.arguments(arguments))
        );
        command = remote::command(
            &job.builder.host,
            job.builder.identity_file.as_deref(),
            &script,
        )?;
        lock.operation = Some("build-complete");
        remote_lock = Some(lock);
    }
    let mut artifacts = BTreeMap::new();
    process::build_output(&mut command, verbose, |line| {
        artifact::parse(line, &manifest, &project.bins, &mut artifacts)
    })?;
    for bin in &project.bins {
        ensure!(
            artifacts.contains_key(bin),
            "builder {} produced no executable artifact for {bin}",
            job.name
        );
    }
    for (bin, path) in &mut artifacts {
        let snapshot = temporary.path().join(bin);
        if job.builder.host == "local" {
            fs::copy(&*path, &snapshot).with_context(|| {
                format!("snapshot artifact {}", path.display())
            })?;
        } else {
            install::copy_remote(
                &job.builder.host,
                job.builder.identity_file.as_deref(),
                path,
                &snapshot,
                verbose,
            )?;
        }
        *path = snapshot;
    }
    if let Some(mut lock) = remote_lock {
        lock.release()?;
    }
    drop(local_lock);
    Ok((temporary, artifacts))
}

fn lock_local(target: &Path) -> Result<File> {
    fs::create_dir_all(target)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(target.join(".cargo-deploy.lock"))?;
    file.lock()
        .context("lock local build through artifact snapshot")?;
    Ok(file)
}

fn sync(
    job: &Job,
    project: &Project,
    sources: &Sources,
    directory: &Path,
    verbose: bool,
) -> Result<()> {
    let filter = sources.filter_file(&project.root)?;
    // A completion marker distinguishes an ordinary failure from a lost SSH
    // session whose remote rsync process may still be modifying the source.
    let server = format!(
        "set -eu; {} set +e; rsync \"$@\"; result=$?; : > {}; exit \"$result\"",
        remote::CARGO_PATH,
        remote::path(&directory.join("lock/sync-complete"))?
    );
    let mut command = Command::new("rsync");
    command
        .args([
            "-a",
            "--delete",
            "--delete-excluded",
            "--protect-args",
            "--safe-links",
        ])
        .arg("--filter")
        .arg(format!("merge {}", filter.path().display()))
        .arg("-e")
        .arg(remote::rsync_shell(job.builder.identity_file.as_deref())?)
        .arg("--rsync-path")
        .arg(format!("sh -c {} sh", remote::quote(&server)))
        .arg("--")
        .arg(project.root.join(""))
        .arg(format!(
            "{}:{}/source/",
            job.builder.host,
            directory.display()
        ));
    process::output(&mut command, verbose)
        .with_context(|| format!("synchronize builder {}", job.name))?;
    Ok(())
}

/// A persistent mkdir lock fails closed after a killed process or lost SSH.
/// It spans synchronization, compilation, and retrieval, never just compilation.
struct RemoteLock {
    host: String,
    identity_file: Option<PathBuf>,
    directory: PathBuf,
    verbose: bool,
    held: bool,
    operation: Option<&'static str>,
}

impl RemoteLock {
    fn acquire(job: &Job, verbose: bool) -> Result<Self> {
        let directory = remote::path(&job.directory)?;
        let script = format!(
            "set -eu; dir={directory}; test ! -L \"$dir\"; mkdir -p \"$dir\"; cd -P \"$dir\"; if ! mkdir lock; then echo 'workspace locked: another deployment or a stale lock; remove lock only after verifying no deployment is running' >&2; exit 1; fi; printf '%s\\n' \"$PWD\""
        );
        let value = remote::run(
            &job.builder.host,
            job.builder.identity_file.as_deref(),
            &script,
            verbose,
        )?;
        let directory = PathBuf::from(value.trim_end_matches('\n'));
        ensure!(
            directory.is_absolute()
                && !value.trim_end_matches('\n').contains('\n'),
            "unexpected remote directory response: {value:?}"
        );
        let lock = Self {
            host: job.builder.host.clone(),
            identity_file: job.builder.identity_file.clone(),
            directory,
            verbose,
            held: true,
            operation: None,
        };
        let path = remote::path(&lock.directory)?;
        remote::run(
            &lock.host,
            lock.identity_file.as_deref(),
            &format!(
                "set -eu; cd {path}; test ! -L source; test ! -L target; mkdir -p source target"
            ),
            verbose,
        )?;
        Ok(lock)
    }

    fn release(&mut self) -> Result<()> {
        let completed = match self.operation {
            Some(name) => format!(
                "test -f {} || {{ echo 'remote operation may still be running; retaining lock' >&2; exit 1; }};",
                remote::path(&self.directory.join("lock").join(name))?
            ),
            None => String::new(),
        };
        let lock = remote::path(&self.directory.join("lock"))?;
        remote::run(
            &self.host,
            self.identity_file.as_deref(),
            &format!("set -eu; {completed} rm -f {lock}/sync-complete {lock}/build-complete; rmdir {lock}"),
            self.verbose,
        )
        .context("release remote workspace lock")?;
        self.held = false;
        Ok(())
    }
}

impl Drop for RemoteLock {
    fn drop(&mut self) {
        if self.held
            && let Err(error) = self.release()
        {
            output::warning(&format!(
                "{error:#}; inspect lock at {}:{}",
                self.host,
                self.directory.join("lock").display()
            ));
        }
    }
}
