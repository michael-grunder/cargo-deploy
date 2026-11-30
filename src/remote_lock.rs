use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::{self, JoinHandle},
};

use anyhow::{Context, Result, ensure};

use crate::{
    output, process,
    progress::JobProgress,
    remote::{self, Remote},
};

const SCRIPT: &str = include_str!("remote_lock.pl");

/// A reservation spans the entire job; each operation independently holds a
/// shared OS lock and checks the reservation token before touching the cache.
/// A new reservation must exclusively lock operations before changing tokens.
/// Thus losing the reservation cannot admit a new job over orphaned work, and
/// delayed commands from an old job cannot run in a newer job's workspace.
pub struct RemoteLock {
    remote: Remote,
    pub directory: PathBuf,
    token: String,
    child: Option<Child>,
    errors: Option<JoinHandle<std::io::Result<String>>>,
    progress: Option<JobProgress>,
}

impl RemoteLock {
    pub fn acquire(
        remote: &Remote,
        directory: &Path,
        verbose: bool,
        progress: Option<JobProgress>,
    ) -> Result<Self> {
        let token = tempfile::Builder::new()
            .prefix("deployment-")
            .rand_bytes(16)
            .tempdir()
            .context("create unique deployment token")?;
        let token = token
            .path()
            .file_name()
            .context("missing deployment token")?
            .to_str()
            .context("deployment token is not UTF-8")?
            .to_owned();
        let script = format!(
            "set -eu; {} dir={}; test ! -L \"$dir\"; mkdir -p \"$dir\"; cd -P \"$dir\"; exec perl -e {} -- hold {}",
            remote::CARGO_PATH,
            remote::path(directory)?,
            remote::quote(SCRIPT),
            remote::quote(&token),
        );
        let mut command = remote.command(&script)?;
        process::show(&command, verbose);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("start remote lock session")?;
        let stdout =
            child.stdout.take().context("missing lock session stdout")?;
        let mut stderr =
            child.stderr.take().context("missing lock session stderr")?;
        let errors = thread::spawn(move || {
            let mut text = String::new();
            stderr.read_to_string(&mut text)?;
            Ok(text)
        });
        let mut lock = Self {
            remote: remote.clone(),
            directory: directory.to_owned(),
            token,
            child: Some(child),
            errors: Some(errors),
            progress,
        };
        let mut response = String::new();
        BufReader::new(stdout)
            .read_line(&mut response)
            .context("read remote lock handshake")?;
        if response.is_empty() {
            lock.release()?;
            anyhow::bail!(
                "remote lock session ended before acquiring the workspace"
            );
        }
        let directory = PathBuf::from(response.trim_end_matches('\n'));
        ensure!(
            directory.is_absolute(),
            "invalid remote lock handshake: {response:?}"
        );
        lock.directory = directory;
        Ok(lock)
    }

    /// Wrap a shell operation, retaining its standard input and arguments
    /// (notably rsync's binary protocol and generated server arguments).
    pub fn script(&self, script: &str) -> Result<String> {
        Ok(format!(
            "set -eu; {} cd {}; exec perl -e {} -- run {} sh -c {} sh \"$@\"",
            remote::CARGO_PATH,
            remote::path(&self.directory)?,
            remote::quote(SCRIPT),
            remote::quote(&self.token),
            remote::quote(script),
        ))
    }

    pub fn command(&self, script: &str) -> Result<Command> {
        self.remote.command(&self.script(script)?)
    }

    /// Keep the reader under an operation lock so a disconnected coordinator
    /// cannot leave artifact retrieval racing the next build.
    pub fn retrieve(
        &self,
        source: &Path,
        destination: &Path,
        verbose: bool,
    ) -> Result<()> {
        ensure!(
            source.is_absolute(),
            "remote artifact is not absolute: {}",
            source.display()
        );
        let mut command =
            self.command(&format!("cat {}", remote::path(source)?))?;
        process::show(&command, verbose);
        let result = command
            .stdin(Stdio::null())
            .stdout(
                File::create(destination)
                    .context("create artifact snapshot")?,
            )
            .output()
            .context("retrieve remote artifact")?;
        ensure!(
            result.status.success(),
            "retrieve {} from {}: {}\n{}",
            source.display(),
            self.remote.host,
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    }

    pub fn release(&mut self) -> Result<()> {
        let Some(mut child) = self.child.take() else {
            return Ok(());
        };
        drop(child.stdin.take());
        let status = child.wait().context("wait for remote lock session");
        let errors = self
            .errors
            .take()
            .context("missing lock diagnostics")?
            .join()
            .map_err(|_| {
                anyhow::anyhow!("lock diagnostics reader panicked")
            })??;
        ensure!(
            status?.success(),
            "lock session on {}:{} failed: {}",
            self.remote.host,
            self.directory.display(),
            errors
        );
        Ok(())
    }
}

impl Drop for RemoteLock {
    fn drop(&mut self) {
        if let Err(error) = self.release() {
            let message = format!("{error:#}");
            if let Some(progress) = &self.progress {
                progress.warning(message);
            } else {
                output::warning(&message);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, OpenOptions},
        io::Write,
    };

    struct Session(Child);

    impl Drop for Session {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn command(directory: &Path, mode: &str, token: &str) -> Command {
        let mut command = Command::new("perl");
        command
            .args(["-e", SCRIPT, "--", mode, token])
            .current_dir(directory);
        command
    }

    fn start(mut command: Command) -> Session {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(!line.is_empty(), "child exited without handshake");
        Session(child)
    }

    fn assert_locked(directory: &Path) {
        let output = command(directory, "hold", "competitor").output().unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("workspace locked")
        );
    }

    #[test]
    fn killed_reservation_releases_and_stale_commands_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let mut first = start(command(directory.path(), "hold", "first"));
        assert_locked(directory.path());
        first.0.kill().unwrap();
        first.0.wait().unwrap();
        let mut second = start(command(directory.path(), "hold", "second"));
        let stale = command(directory.path(), "run", "first")
            .args(["sh", "-c", "touch should-not-exist"])
            .output()
            .unwrap();
        assert!(!stale.status.success());
        assert!(
            String::from_utf8_lossy(&stale.stderr).contains("session expired")
        );
        assert!(!directory.path().join("should-not-exist").exists());
        drop(second.0.stdin.take());
        assert!(second.0.wait().unwrap().success());
        // Ordinary completion also invalidates delayed requests, even before
        // another coordinator has acquired the cache.
        let stale = command(directory.path(), "run", "second")
            .args(["sh", "-c", "touch should-not-exist"])
            .output()
            .unwrap();
        assert!(!stale.status.success());
        assert!(!directory.path().join("should-not-exist").exists());
    }

    #[test]
    fn orphaned_operation_and_descendants_retain_the_os_lock() {
        let directory = tempfile::tempdir().unwrap();
        let mut holder = start(command(directory.path(), "hold", "first"));
        let mut operation = command(directory.path(), "run", "first");
        operation.args([
            "sh",
            "-c",
            "printf 'ready\\n'; read answer; printf '%s' \"$answer\" > result",
        ]);
        let mut operation = start(operation);
        holder.0.kill().unwrap();
        holder.0.wait().unwrap();
        assert_locked(directory.path());
        // Kill the Perl wrapper too. The shell it started must still protect
        // the cache until it exits, independent of both parent processes.
        let mut input = operation.0.stdin.take().unwrap();
        operation.0.kill().unwrap();
        operation.0.wait().unwrap();
        assert_locked(directory.path());
        input.write_all(b"finished\n").unwrap();
        drop(input);
        let lock = OpenOptions::new()
            .write(true)
            .open(directory.path().join(".deploy-operation"))
            .unwrap();
        lock.lock().unwrap();
        assert_eq!(
            fs::read_to_string(directory.path().join("result")).unwrap(),
            "finished"
        );
        drop(lock);
        let _next = start(command(directory.path(), "hold", "second"));
    }
}
