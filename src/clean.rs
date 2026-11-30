use std::{collections::BTreeSet, fs, path::Path};

use anyhow::{Context, Result, ensure};

use crate::{
    cli::Clean,
    config::Config,
    deploy,
    output::{Status, status},
    plan, project,
    remote::Location,
};

pub fn run(options: &Clean, config: &Config, verbose: bool) -> Result<()> {
    let selected = config.select(&options.host, &options.group)?;
    ensure!(!selected.is_empty(), "no deployment hosts selected");
    let metadata =
        project::metadata(options.manifest_path.as_deref(), verbose)?;
    let root = metadata.workspace_root.as_std_path().canonicalize()?;
    let id = project::project_id(&root);
    let builders: BTreeSet<_> = selected
        .iter()
        .map(|name| &config.hosts[name].builder)
        .collect();
    let mut local_cleaned = false;
    let mut failures = 0;
    for name in builders {
        let location = config.builders[name].location();
        let directory = plan::builder_directory(config, name, &id);
        let target = match &location {
            Location::Local => {
                if local_cleaned {
                    continue;
                }
                local_cleaned = true;
                metadata.target_directory.as_std_path().to_path_buf()
            }
            Location::Remote(_) => directory.join("target"),
        };
        let description = format!("{location}:{}", target.display());
        if options.dry_run {
            status(Status::Check, name, &format!("would clean {description}"));
            continue;
        }
        let result = match &location {
            Location::Local => local(&root, &target),
            Location::Remote(remote) => {
                deploy::clean_remote(remote, &directory, verbose)
            }
        };
        match result {
            Ok(()) => {
                status(Status::Ok, name, &format!("cleaned {description}"));
            }
            Err(error) => {
                failures += 1;
                status(
                    Status::Fail,
                    name,
                    &format!("clean {description}: {error:#}"),
                );
            }
        }
    }
    ensure!(
        failures == 0,
        "{failures} build caches could not be cleaned"
    );
    Ok(())
}

fn local(root: &Path, target: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_dir(),
        "build cache is not a directory: {}",
        target.display()
    );
    // Compare fully resolved paths: a workspace reached through a symlinked
    // ancestor (such as macOS /tmp or /var) would otherwise look unrelated
    // to its own target directory and defeat this guard.
    let target = target.canonicalize()?;
    let root = root
        .canonicalize()
        .with_context(|| format!("resolve workspace {}", root.display()))?;
    ensure!(
        !root.starts_with(&target),
        "refusing to clean the workspace or one of its ancestors: {}",
        target.display()
    );
    let _lock = deploy::lock_local(&target)?;
    // Keep the lock inode in place so waiting deployments share the same lock.
    for entry in fs::read_dir(&target)? {
        let entry = entry?;
        if entry.file_name() == ".cargo-deploy.lock" {
            continue;
        }
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        }
        .with_context(|| format!("remove {}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_workspace_and_ancestors() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("keep"), "source").unwrap();
        assert!(local(&root, &root).is_err());
        assert!(local(&root, temporary.path()).is_err());
        assert!(root.join("keep").exists());
        local(&root, &root.join("absent")).unwrap();
        assert!(!root.join("absent").exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_workspace_reached_through_a_symlinked_path() {
        use std::os::unix::fs::symlink;

        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("keep"), "source").unwrap();
        let linked = temporary.path().join("linked");
        symlink(&root, &linked).unwrap();
        assert!(local(&linked, &root).is_err());
        assert!(local(&root, &linked).is_err());
        assert!(root.join("keep").exists());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_lock_inode_and_does_not_follow_symlinks() {
        use std::os::unix::{fs::MetadataExt, fs::symlink};

        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let target = root.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(root.join("source"), "keep").unwrap();
        fs::create_dir_all(target.join("release/deps")).unwrap();
        fs::write(target.join("release/deps/artifact"), "remove").unwrap();
        fs::write(target.join(".hidden"), "remove").unwrap();
        symlink(root, target.join("outside")).unwrap();
        let lock = target.join(".cargo-deploy.lock");
        fs::write(&lock, "").unwrap();
        let inode = fs::metadata(&lock).unwrap().ino();
        local(root, &target).unwrap();
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
        assert_eq!(fs::metadata(lock).unwrap().ino(), inode);
        assert!(root.join("source").exists());
        symlink(&target, root.join("linked-target")).unwrap();
        assert!(local(root, &root.join("linked-target")).is_err());
    }
}
