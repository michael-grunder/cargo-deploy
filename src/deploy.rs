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
    plan::{Destination, Job, Plan},
    process,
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
    output::heading(&format!(
        "Deploying {} v{}",
        project.package.name, project.package.version
    ));
    let mut total = Summary::default();
    thread::scope(|scope| {
        // Joining lazily would serialize the builder jobs.
        #[expect(clippy::needless_collect)]
        let workers: Vec<_> = plan
            .jobs
            .iter()
            .map(|job| {
                scope.spawn(move || worker(job, project, sources, verbose))
            })
            .collect();
        for (worker, job) in workers.into_iter().zip(&plan.jobs) {
            total += worker.join().unwrap_or_else(|_| {
                status(Status::Fail, &job.name, "worker panicked");
                Summary::build_failed(job)
            });
        }
    });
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
) -> Summary {
    let start = Instant::now();
    status(
        Status::Build,
        &job.name,
        &format!("{}: starting", job.location),
    );
    for destination in &job.destinations {
        status(Status::Wait, &destination.name, &job.name);
    }
    let (_snapshots, artifacts) = match build(job, project, sources, verbose) {
        Ok(result) => result,
        Err(error) => {
            status(Status::Fail, &job.name, &format!("{error:#}"));
            for destination in &job.destinations {
                status(Status::Skip, &destination.name, "builder failed");
            }
            return Summary::build_failed(job);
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
    for destinations in job.destinations.chunks(INSTALL_FAN_OUT) {
        thread::scope(|scope| {
            // Spawn the bounded batch before waiting for any installation.
            #[expect(clippy::needless_collect)]
            let workers: Vec<_> = destinations
                .iter()
                .map(|destination| {
                    let artifacts = &artifacts;
                    scope.spawn(move || {
                        install_all(destination, artifacts, verbose)
                    })
                })
                .collect();
            for (worker, destination) in workers.into_iter().zip(destinations) {
                let result = worker.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("installation worker panicked"))
                });
                if let Err(error) = result {
                    summary.failed += 1;
                    status(
                        Status::Fail,
                        &destination.name,
                        &format!("{error:#}"),
                    );
                } else {
                    summary.installed += 1;
                }
            }
        });
    }
    summary
}

fn install_all(
    destination: &Destination,
    artifacts: &Artifacts,
    verbose: bool,
) -> Result<()> {
    for (binary, source) in artifacts {
        install::install(destination, binary, source, verbose)?;
        status(
            Status::Ok,
            &destination.name,
            &destination.directory.join(binary).display().to_string(),
        );
    }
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
) -> Result<(TempDir, Artifacts)> {
    let snapshots = tempfile::Builder::new()
        .prefix(".cargo-deploy-")
        .tempdir()
        .context("create artifact snapshot directory")?;
    let directory = snapshots.path();
    let artifacts = match &job.location {
        Location::Local => build_local(job, project, directory, verbose),
        Location::Remote(remote) => build_remote(
            job,
            remote,
            project,
            sources.context("missing source inventory")?,
            directory,
            verbose,
        ),
    }?;
    Ok((snapshots, artifacts))
}

fn build_local(
    job: &Job,
    project: &Project,
    snapshots: &Path,
    verbose: bool,
) -> Result<Artifacts> {
    // Held through snapshotting so an overlapping invocation cannot replace
    // the artifacts between Cargo reporting and copying them.
    let _lock = lock_local(&project.target_dir)?;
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
    let artifacts =
        run_build(job, &mut command, &project.manifest, project, verbose)?;
    snapshot(artifacts, snapshots, |source, destination| {
        fs::copy(source, destination)
            .map(drop)
            .with_context(|| format!("snapshot artifact {}", source.display()))
    })
}

fn build_remote(
    job: &Job,
    remote: &Remote,
    project: &Project,
    sources: &Sources,
    snapshots: &Path,
    verbose: bool,
) -> Result<Artifacts> {
    let mut lock = RemoteLock::acquire(remote, &job.directory, verbose)?;
    sync(job, &mut lock, project, sources, verbose)?;
    let source = lock.directory.join("source");
    let manifest = source.join(project.manifest.strip_prefix(&project.root)?);
    let script = format!(
        "set -eu; {} cd {}; export CARGO_TARGET_DIR={}; set +e; {}; result=$?; : > {}; exit \"$result\"",
        remote::CARGO_PATH,
        remote::path(&source)?,
        remote::path(&lock.directory.join("target"))?,
        remote::words(&job.command),
        remote::path(&lock.marker(Marker::Build))?,
    );
    let mut command = remote.command(&script)?;
    lock.pending = Some(Marker::Build);
    let artifacts = run_build(job, &mut command, &manifest, project, verbose)?;
    let artifacts = snapshot(artifacts, snapshots, |source, destination| {
        install::retrieve(remote, source, destination, verbose)
    })?;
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
) -> Result<Artifacts> {
    let mut artifacts = Artifacts::new();
    process::build_output(command, verbose, |line| {
        artifact::parse(line, manifest, &project.bins, &mut artifacts)
    })?;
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
    mut copy: impl FnMut(&Path, &Path) -> Result<()>,
) -> Result<Artifacts> {
    artifacts
        .into_iter()
        .map(|(bin, path)| {
            let snapshot = directory.join(&bin);
            copy(&path, &snapshot)?;
            Ok((bin, snapshot))
        })
        .collect()
}

fn lock_local(target: &Path) -> Result<File> {
    fs::create_dir_all(target)
        .with_context(|| format!("create {}", target.display()))?;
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
}

impl Marker {
    const ALL: [Self; 2] = [Self::Sync, Self::Build];

    const fn file_name(self) -> &'static str {
        match self {
            Self::Sync => "sync-complete",
            Self::Build => "build-complete",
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
}

impl RemoteLock {
    fn acquire(
        remote: &Remote,
        directory: &Path,
        verbose: bool,
    ) -> Result<Self> {
        let directory = remote::path(directory)?;
        // Creating source/ and target/ is idempotent and safe before taking
        // the lock; cargo-deploy never creates symlinks in its workspaces.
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
            output::warning(&format!(
                "{error:#}; inspect lock at {}:{}",
                self.remote.host,
                self.directory.join("lock").display()
            ));
        }
    }
}
