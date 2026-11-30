use std::{fs, path::Path};

use anyhow::{Context, Result, ensure};

use crate::{
    plan::Destination,
    process,
    remote::{self, Location, Remote},
};

/// Atomically replace `binary` in the destination's directory with the
/// local file `source`.
pub fn install(
    destination: &Destination,
    binary: &str,
    source: &Path,
    verbose: bool,
) -> Result<()> {
    match &destination.location {
        Location::Local => local(&destination.directory, binary, source),
        Location::Remote(remote) => remote_install(
            remote,
            &destination.directory,
            binary,
            source,
            verbose,
        )
        .with_context(|| format!("install on {}", destination.name)),
    }
}

#[cfg(unix)]
fn executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .context("set executable permissions")
}

#[cfg(not(unix))]
fn executable(_path: &Path) -> Result<()> {
    anyhow::bail!("local installation requires Linux or macOS")
}

fn local(directory: &Path, binary: &str, source: &Path) -> Result<()> {
    fs::create_dir_all(directory)
        .with_context(|| format!("create {}", directory.display()))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".cargo-ssh-deploy-")
        .tempfile_in(directory)
        .with_context(|| {
            format!("stage executable in {}", directory.display())
        })?;
    let mut input = fs::File::open(source)
        .with_context(|| format!("open artifact {}", source.display()))?;
    std::io::copy(&mut input, &mut temporary).context("copy executable")?;
    executable(temporary.path())?;
    temporary.as_file().sync_all().context("flush executable")?;
    temporary
        .persist(directory.join(binary))
        .map_err(|e| e.error)
        .with_context(|| {
            format!("replace {}", directory.join(binary).display())
        })?;
    Ok(())
}

fn remote_install(
    remote: &Remote,
    directory: &Path,
    binary: &str,
    source: &Path,
    verbose: bool,
) -> Result<()> {
    // A single SSH session owns the temporary file and traps transfer failures.
    let directory = remote::path(directory)?;
    let binary = remote::quote(binary);
    let file = fs::File::open(source)
        .with_context(|| format!("open artifact {}", source.display()))?;
    let expected = file.metadata()?.len();
    // cat can succeed on a truncated SSH stream; verify its exact byte count.
    let script = format!(
        "set -eu; dir={directory}; mkdir -p \"$dir\"; cd -P \"$dir\"; tmp=$(mktemp .cargo-ssh-deploy-XXXXXXXXXX); trap 'rm -f \"$tmp\"' EXIT; trap 'exit 1' HUP INT TERM; cat > \"$tmp\"; test \"$(wc -c < \"$tmp\" | tr -d ' ')\" = {expected}; chmod 755 \"$tmp\"; test ! -d {binary}; mv -f \"$tmp\" {binary}"
    );
    let mut command = remote.command(&script)?;
    process::show(&command, verbose);
    let output = command.stdin(file).output().context("start ssh")?;
    ensure!(
        output.status.success(),
        "ssh exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_replacement_keeps_open_old_inode_and_failed_copy() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("app");
        let source = dir.path().join("source");
        fs::write(&target, b"old").unwrap();
        let old = fs::File::open(&target).unwrap();
        fs::write(&source, b"new").unwrap();
        local(dir.path(), "app", &source).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(std::io::read_to_string(old).unwrap(), "old");
        assert!(local(dir.path(), "app", &dir.path().join("missing")).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }
}
