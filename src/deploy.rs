use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    ops::AddAssign,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;

use crate::{
    artifact, install,
    output::{self, Status, status},
    plan::{Destination, Job, Operation, Plan},
    process,
    progress::{JobProgress, Reporter},
    project::Project,
    remote::{self, Location, Remote},
    source::Sources,
};

/// Maximum concurrent installations per builder. Every builder still makes
/// progress independently.
const INSTALL_FAN_OUT: usize = 4;

/// Binary names mapped to local artifact paths.
type Artifacts = BTreeMap<String, PathBuf>;

#[derive(Default)]
struct Summary {
    builds_ok: usize,
    builds_failed: usize,
    installed: usize,
    failed: usize,
    skipped: usize,
}

impl Summary {
    fn build_failed(job: &Job) -> Self {
        Self {
            builds_failed: 1,
            skipped: job.destinations.len(),
            ..Self::default()
        }
    }

    const fn complete(&self) -> bool {
        self.builds_failed == 0 && self.failed == 0 && self.skipped == 0
    }
}

impl AddAssign for Summary {
    fn add_assign(&mut self, other: Self) {
        self.builds_ok += other.builds_ok;
        self.builds_failed += other.builds_failed;
        self.installed += other.installed;
        self.failed += other.failed;
        self.skipped += other.skipped;
    }
}

pub fn execute(
    plan: &Plan,
    project: &Project,
    sources: Option<&Sources>,
    verbose: bool,
) -> Result<()> {
    let start = Instant::now();
    let reporter = Reporter::detect(plan, verbose);
    output::heading(&format!(
        "Deploying {} v{}",
        project.package.name, project.package.version
    ));
    let (total, deferred) = reporter.run(plan, |progress| {
        let mut total = Summary::default();
        thread::scope(|scope| {
            // Joining lazily would serialize the builder jobs.
            #[expect(clippy::needless_collect)]
            let workers: Vec<_> = plan
                .jobs
                .iter()
                .enumerate()
                .map(|(job_index, job)| {
                    let job_progress = progress.job(job_index, job);
                    scope.spawn(move || {
                        worker(job, project, sources, verbose, &job_progress)
                    })
                })
                .collect();
            for (job_index, (worker, job)) in
                workers.into_iter().zip(&plan.jobs).enumerate()
            {
                total += worker.join().unwrap_or_else(|_| {
                    progress.worker_panicked(job_index, job);
                    Summary::build_failed(job)
                });
            }
        });
        total
    });
    reporter.print_deferred(&deferred);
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
    ensure!(total.complete(), "deployment incomplete");
    Ok(())
}

/// Build one job and install its artifacts, reporting rather than
/// propagating failures so that other jobs are unaffected.
fn worker(
    job: &Job,
    project: &Project,
    sources: Option<&Sources>,
    verbose: bool,
    progress: &JobProgress,
) -> Summary {
    let start = Instant::now();
    progress.started();
    if job.operation == Operation::CargoInstall {
        return install_local_package(job, project, verbose, progress);
    }
    let (_snapshots, artifacts) =
        match build(job, project, sources, verbose, progress) {
            Ok(result) => result,
            Err(error) => {
                progress.build_failed(&error);
                return Summary::build_failed(job);
            }
        };
    progress.built(start.elapsed(), INSTALL_FAN_OUT);
    let mut summary = Summary {
        builds_ok: 1,
        ..Summary::default()
    };
    for (chunk_index, destinations) in
        job.destinations.chunks(INSTALL_FAN_OUT).enumerate()
    {
        let base_index = chunk_index * INSTALL_FAN_OUT;
        thread::scope(|scope| {
            // Spawn the bounded batch before waiting for any installation.
            #[expect(clippy::needless_collect)]
            let workers: Vec<_> = destinations
                .iter()
                .enumerate()
                .map(|(offset, destination)| {
                    let artifacts = &artifacts;
                    let dest_index = base_index + offset;
                    scope.spawn(move || {
                        install_all(
                            destination,
                            dest_index,
                            artifacts,
                            verbose,
                            progress,
                        )
                    })
                })
                .collect();
            for (offset, (worker, destination)) in
                workers.into_iter().zip(destinations).enumerate()
            {
                let dest_index = base_index + offset;
                let result = worker.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("installation worker panicked"))
                });
                if let Err(error) = result {
                    summary.failed += 1;
                    progress.install_failed(
                        dest_index,
                        &destination.name,
                        &error,
                    );
                } else {
                    summary.installed += 1;
                }
            }
        });
    }
    summary
}

/// Cargo owns both the build and installation transaction, including its
/// package tracking. Do not copy its artifacts again after it succeeds.
fn install_local_package(
    job: &Job,
    project: &Project,
    verbose: bool,
    progress: &JobProgress,
) -> Summary {
    let start = Instant::now();
    let result = (|| -> Result<()> {
        progress.locking_local();
        let _lock = lock_local(&project.target_dir)?;
        progress.building();
        let mut command = local_command(job, project)?;
        configure_progress(&mut command, progress);
        // A successful cargo install may emit no artifacts when up to date.
        // Its exit status, rather than artifact discovery, confirms installation.
        let mut artifacts = Artifacts::new();
        process::build_output(
            &mut command,
            verbose,
            |line| {
                let parsed = artifact::parse(
                    line,
                    &project.manifest,
                    &project.bins,
                    &mut artifacts,
                )?;
                if let Some(target) = parsed.compiled {
                    progress.artifact_compiled(&target);
                }
                Ok(parsed.diagnostics)
            },
            |line| progress.cargo_stderr(line),
        )
        .context("local cargo install")
    })();
    if let Err(error) = result {
        progress.build_failed(&error);
        return Summary::build_failed(job);
    }
    progress.built(start.elapsed(), 1);
    let destination = &job.destinations[0];
    for binary in &project.bins {
        progress.installed_binary(
            &destination.name,
            &destination.directory.join(binary),
        );
    }
    progress.deployed(0, &destination.directory, &project.bins);
    Summary {
        builds_ok: 1,
        installed: 1,
        ..Summary::default()
    }
}

fn local_command(job: &Job, project: &Project) -> Result<Command> {
    let (program, arguments) =
        job.command.split_first().context("empty build command")?;
    let mut command = if program == "cargo" {
        Command::new(process::cargo())
    } else {
        Command::new(program)
    };
    command
        .args(arguments)
        .current_dir(&project.root)
        .env("CARGO_TARGET_DIR", &project.target_dir);
    Ok(command)
}

fn configure_progress(command: &mut Command, progress: &JobProgress) {
    if progress.wants_cargo_progress() {
        command
            .env("CARGO_TERM_PROGRESS_WHEN", "always")
            .env("CARGO_TERM_PROGRESS_WIDTH", "120");
    }
}

fn install_all(
    destination: &Destination,
    dest_index: usize,
    artifacts: &Artifacts,
    verbose: bool,
    progress: &JobProgress,
) -> Result<()> {
    let total = artifacts.len();
    let mut binaries = Vec::with_capacity(total);
    for (index, (binary, source)) in artifacts.iter().enumerate() {
        let installed_path = destination.directory.join(binary);
        progress.installing(dest_index, &installed_path, index + 1, total);
        install::install(destination, binary, source, verbose)?;
        progress.installed_binary(&destination.name, &installed_path);
        binaries.push(binary.clone());
    }
    progress.deployed(dest_index, &destination.directory, &binaries);
    Ok(())
}

/// Build the job and snapshot its artifacts into a temporary directory, so
/// installation needs no builder lock and later builds cannot change the
/// artifacts mid-transfer. The directory lives as long as the returned guard.
fn build(
    job: &Job,
    project: &Project,
    sources: Option<&Sources>,
    verbose: bool,
    progress: &JobProgress,
) -> Result<(TempDir, Artifacts)> {
    let snapshots = tempfile::Builder::new()
        .prefix(".cargo-ssh-deploy-")
        .tempdir()
        .context("create artifact snapshot directory")?;
    let directory = snapshots.path();
    let artifacts = match &job.location {
        Location::Local => {
            build_local(job, project, directory, verbose, progress)
        }
        Location::Remote(remote) => build_remote(
            job,
            remote,
            project,
            sources.context("missing source inventory")?,
            directory,
            verbose,
            progress,
        ),
    }?;
    Ok((snapshots, artifacts))
}

fn build_local(
    job: &Job,
    project: &Project,
    snapshots: &Path,
    verbose: bool,
    progress: &JobProgress,
) -> Result<Artifacts> {
    progress.locking_local();
    // Held through snapshotting so an overlapping invocation cannot replace
    // the artifacts between Cargo reporting and copying them.
    let _lock = lock_local(&project.target_dir)?;
    progress.building();
    let mut command = local_command(job, project)?;
    configure_progress(&mut command, progress);
    let artifacts = run_build(
        job,
        &mut command,
        &project.manifest,
        project,
        verbose,
        progress,
    )?;
    let total = artifacts.len();
    snapshot(
        artifacts,
        snapshots,
        |index, binary, source, destination| {
            progress.staging(binary, index + 1, total);
            fs::copy(source, destination).map(drop).with_context(|| {
                format!("snapshot artifact {}", source.display())
            })
        },
    )
}

fn build_remote(
    job: &Job,
    remote: &Remote,
    project: &Project,
    sources: &Sources,
    snapshots: &Path,
    verbose: bool,
    progress: &JobProgress,
) -> Result<Artifacts> {
    progress.connecting(&remote.host);
    let mut lock = RemoteLock::acquire(
        remote,
        &job.directory,
        verbose,
        Some(progress.clone()),
    )?;
    progress.syncing(&remote.host);
    sync(job, &mut lock, project, sources, verbose)?;
    progress.building();
    let source = lock.directory.join("source");
    let manifest = source.join(project.manifest.strip_prefix(&project.root)?);
    let progress_env = if progress.wants_cargo_progress() {
        "export CARGO_TERM_PROGRESS_WHEN=always CARGO_TERM_PROGRESS_WIDTH=120; "
    } else {
        ""
    };
    let script = format!(
        "set -eu; {} cd {}; export CARGO_TARGET_DIR={}; {}set +e; {}; result=$?; : > {}; exit \"$result\"",
        remote::CARGO_PATH,
        remote::path(&source)?,
        remote::path(&lock.directory.join("target"))?,
        progress_env,
        remote::words(&job.command),
        remote::path(&lock.marker(Marker::Build))?,
    );
    let mut command = remote.command(&script)?;
    lock.pending = Some(Marker::Build);
    let artifacts =
        run_build(job, &mut command, &manifest, project, verbose, progress)?;
    let total = artifacts.len();
    let artifacts = snapshot(
        artifacts,
        snapshots,
        |index, binary, source, destination| {
            progress.retrieving(binary, index + 1, total, &remote.host);
            install::retrieve(remote, source, destination, verbose)
        },
    )?;
    lock.release()?;
    Ok(artifacts)
}

/// Run a build, collecting the selected package's executables from Cargo's
/// JSON messages.
fn run_build(
    job: &Job,
    command: &mut Command,
    manifest: &Path,
    project: &Project,
    verbose: bool,
    progress: &JobProgress,
) -> Result<Artifacts> {
    let mut artifacts = Artifacts::new();
    let stderr_progress = progress.clone();
    process::build_output(
        command,
        verbose,
        |line| {
            let parsed =
                artifact::parse(line, manifest, &project.bins, &mut artifacts)?;
            if let Some(target) = parsed.compiled {
                progress.artifact_compiled(&target);
            }
            Ok(parsed.diagnostics)
        },
        move |line| stderr_progress.cargo_stderr(line),
    )?;
    for bin in &project.bins {
        ensure!(
            artifacts.contains_key(bin),
            "builder {} produced no executable artifact for {bin}",
            job.name
        );
    }
    Ok(artifacts)
}

fn snapshot(
    artifacts: Artifacts,
    directory: &Path,
    mut copy: impl FnMut(usize, &str, &Path, &Path) -> Result<()>,
) -> Result<Artifacts> {
    artifacts
        .into_iter()
        .enumerate()
        .map(|(index, (bin, path))| {
            let snapshot = directory.join(&bin);
            copy(index, &bin, &path, &snapshot)?;
            Ok((bin, snapshot))
        })
        .collect()
}

pub fn lock_local(target: &Path) -> Result<File> {
    fs::create_dir_all(target)
        .with_context(|| format!("create {}", target.display()))?;
    // Keep the lock shared with binaries installed under the former name.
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

/// Clean only the target sibling while holding the deployment lock.
pub fn clean_remote(
    remote: &Remote,
    directory: &Path,
    verbose: bool,
) -> Result<()> {
    let mut lock = RemoteLock::acquire(remote, directory, verbose, None)?;
    let script = format!(
        "set -eu; cd {}; test ! -L target; set +e; rm -rf ./target; result=$?; : > {}; exit \"$result\"",
        remote::path(&lock.directory)?,
        remote::path(&lock.marker(Marker::Clean))?,
    );
    lock.pending = Some(Marker::Clean);
    remote
        .run(&script, verbose)
        .context("remove remote build artifacts")?;
    lock.release()
}

fn sync(
    job: &Job,
    lock: &mut RemoteLock,
    project: &Project,
    sources: &Sources,
    verbose: bool,
) -> Result<()> {
    let filter = sources.filter_file(&project.root)?;
    // A completion marker distinguishes an ordinary failure from a lost SSH
    // session whose remote rsync process may still be modifying the source.
    // Keep paths in our quoted script so older rsyncs need no -s support.
    let server = format!(
        "set -eu; {} cd {}; set +e; rsync \"$@\"; result=$?; : > {}; exit \"$result\"",
        remote::CARGO_PATH,
        remote::path(&lock.directory.join("source"))?,
        remote::path(&lock.marker(Marker::Sync))?
    );
    let mut command = Command::new("rsync");
    command
        .env("RSYNC_PROTECT_ARGS", "0")
        .args(["-a", "--delete", "--safe-links"])
        .arg("--filter")
        .arg(format!("merge {}", filter.path().display()))
        .arg("-e")
        .arg(lock.remote.rsync_shell()?)
        .arg("--rsync-path")
        .arg(format!("sh -c {} sh", remote::quote(&server)))
        .arg("--")
        .arg(project.root.join(""))
        .arg(format!("{}:./", lock.remote.host));
    lock.pending = Some(Marker::Sync);
    process::output(&mut command, verbose)
        .with_context(|| format!("synchronize builder {}", job.name))?;
    Ok(())
}

/// A remote operation that writes a completion file inside the lock
/// directory once it has exited, however it exited.
#[derive(Clone, Copy)]
enum Marker {
    Sync,
    Build,
    Clean,
}

impl Marker {
    const ALL: [Self; 3] = [Self::Sync, Self::Build, Self::Clean];

    const fn file_name(self) -> &'static str {
        match self {
            Self::Sync => "sync-complete",
            Self::Build => "build-complete",
            Self::Clean => "clean-complete",
        }
    }
}

/// A persistent mkdir lock fails closed after a killed process or lost SSH.
/// It spans synchronization, compilation, and retrieval, never just
/// compilation.
struct RemoteLock {
    remote: Remote,
    /// The canonical remote workspace directory, containing `lock/`.
    directory: PathBuf,
    verbose: bool,
    held: bool,
    /// The most recently started remote operation, whose marker must exist
    /// before releasing; otherwise that operation may still be running.
    pending: Option<Marker>,
    progress: Option<JobProgress>,
}

impl RemoteLock {
    fn acquire(
        remote: &Remote,
        directory: &Path,
        verbose: bool,
        progress: Option<JobProgress>,
    ) -> Result<Self> {
        let directory = remote::path(directory)?;
        // Creating source/ and target/ is idempotent and safe before taking
        // the lock; cargo-ssh-deploy never creates symlinks in its workspaces.
        let script = format!(
            "set -eu; dir={directory}; test ! -L \"$dir\"; mkdir -p \"$dir\"; cd -P \"$dir\"; test ! -L source; test ! -L target; mkdir -p source target; if ! mkdir lock; then echo 'workspace locked: another deployment or a stale lock; remove lock only after verifying no deployment is running' >&2; exit 1; fi; printf '%s\\n' \"$PWD\""
        );
        let value = remote.run(&script, verbose)?;
        let value = value.strip_suffix('\n').unwrap_or(&value);
        let directory = PathBuf::from(value);
        ensure!(
            directory.is_absolute() && !value.contains('\n'),
            "unexpected remote directory response: {value:?}"
        );
        Ok(Self {
            remote: remote.clone(),
            directory,
            verbose,
            held: true,
            pending: None,
            progress,
        })
    }

    fn marker(&self, marker: Marker) -> PathBuf {
        self.directory.join("lock").join(marker.file_name())
    }

    fn release(&mut self) -> Result<()> {
        let completed = match self.pending {
            Some(marker) => format!(
                "test -f {} || {{ echo 'remote operation may still be running; retaining lock' >&2; exit 1; }};",
                remote::path(&self.marker(marker))?
            ),
            None => String::new(),
        };
        let markers = Marker::ALL
            .iter()
            .map(|&marker| remote::path(&self.marker(marker)))
            .collect::<Result<Vec<_>>>()?
            .join(" ");
        let lock = remote::path(&self.directory.join("lock"))?;
        self.remote
            .run(
                &format!("set -eu; {completed} rm -f {markers}; rmdir {lock}"),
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
            let message = format!(
                "{error:#}; inspect lock at {}:{}",
                self.remote.host,
                self.directory.join("lock").display()
            );
            if let Some(progress) = &self.progress {
                progress.warning(message);
            } else {
                output::warning(&message);
            }
        }
    }
}
