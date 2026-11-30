use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, ensure};
use ignore::WalkBuilder;
use tempfile::NamedTempFile;

use crate::project::Project;

pub struct Sources {
    paths: BTreeSet<PathBuf>,
}

impl Sources {
    pub fn discover(project: &Project) -> Result<Self> {
        let root = project.root.clone();
        let target = project.target_dir.clone();
        let mut paths = BTreeSet::new();
        let walker = WalkBuilder::new(&root)
            .hidden(false)
            .require_git(false)
            .follow_links(false)
            .filter_entry(move |entry| !excluded(entry.path(), &root, &target))
            .build();
        for entry in walker {
            let entry = entry.context("read workspace source tree")?;
            if let Some(error) = entry.error() {
                anyhow::bail!("invalid ignore rules: {error}");
            }
            if entry.depth() > 0 {
                paths.insert(entry.into_path());
            }
        }
        // Git's tracked files take precedence over ignore rules, but never secrets.
        if project
            .root
            .ancestors()
            .any(|p| p.join(".git").is_file() || p.join(".git/HEAD").is_file())
        {
            let output = Command::new("git")
                .current_dir(&project.root)
                .args(["ls-files", "--cached", "-z", "--", "."])
                .output()
                .context("list tracked sources with git")?;
            ensure!(
                output.status.success(),
                "git ls-files failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            for name in
                output.stdout.split(|b| *b == 0).filter(|b| !b.is_empty())
            {
                let name = std::str::from_utf8(name).context(
                    "non-UTF-8 source paths are unsupported for remote sync",
                )?;
                let path = project.root.join(name);
                if fs::symlink_metadata(&path).is_ok()
                    && !excluded(&path, &project.root, &project.target_dir)
                {
                    paths.insert(path);
                }
            }
        }
        let files: Vec<_> = paths.iter().cloned().collect();
        for path in files {
            for parent in
                path.ancestors().skip(1).take_while(|p| *p != project.root)
            {
                paths.insert(parent.to_path_buf());
            }
        }
        for path in &paths {
            let metadata = fs::symlink_metadata(path).with_context(|| {
                format!("inspect source {}", path.display())
            })?;
            if metadata.is_symlink() {
                let resolved = path.canonicalize().with_context(|| {
                    format!("resolve source symlink {}", path.display())
                })?;
                ensure!(
                    resolved.starts_with(&project.root)
                        && paths.contains(&resolved)
                        && resolved.is_file(),
                    "source symlink must point to an included workspace file: {}",
                    path.display()
                );
            } else {
                ensure!(
                    metadata.is_file() || metadata.is_dir(),
                    "unsupported source file type: {}",
                    path.display()
                );
            }
        }
        for required in &project.inputs {
            ensure!(
                paths.contains(required),
                "required build input {} is excluded by ignore or secret rules; include it before remote deployment",
                required.display()
            );
        }
        Ok(Self { paths })
    }

    pub fn filter_file(&self, root: &Path) -> Result<NamedTempFile> {
        let mut file = tempfile::Builder::new()
            .prefix(".cargo-deploy-")
            .tempfile()?;
        for path in &self.paths {
            let relative = path.strip_prefix(root)?.to_str().context(
                "non-UTF-8 source paths are unsupported for remote sync",
            )?;
            ensure!(
                !relative.contains(['\n', '\r']),
                "newline in source filename: {relative:?}"
            );
            let suffix = if path.is_dir() { "/" } else { "" };
            writeln!(file, "S /{}{suffix}", escape_pattern(relative))?;
        }
        // Sender-only rules permit deletion without openrsync's buggy
        // --delete-excluded protocol handling.
        writeln!(file, "H *")?;
        file.flush()?;
        Ok(file)
    }
}

fn escape_pattern(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '*' => escaped.push_str("[*]"),
            '?' => escaped.push_str("[?]"),
            '[' => escaped.push_str("[[]"),
            '\\' => escaped.push_str("[\\\\]"),
            c => escaped.push(c),
        }
    }
    escaped
}

fn excluded(path: &Path, root: &Path, target: &Path) -> bool {
    if path.starts_with(target) || path.starts_with(root.join("target")) {
        return true;
    }
    // A source module named src/target is not a Cargo cache directory.
    if path
        .ancestors()
        .take_while(|ancestor| *ancestor != root)
        .any(|ancestor| {
            ancestor.file_name().is_some_and(|name| name == "target")
                && ancestor
                    .parent()
                    .is_some_and(|parent| parent.join("Cargo.toml").is_file())
        })
    {
        return true;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return true;
    };
    relative.components().any(|part| {
        let name = part.as_os_str().to_string_lossy();
        matches!(
            name.as_ref(),
            ".git"
                | ".ssh"
                | ".aws"
                | ".gnupg"
                | "credentials"
                | "credentials.toml"
                | "id_rsa"
                | "id_ed25519"
        ) || name.starts_with(".env")
            || name.starts_with(".cargo-deploy-")
            || name.ends_with(".pem")
            || name.ends_with(".key")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_caches_are_excluded_at_any_depth() {
        let root = Path::new("/project");
        for name in [
            ".env",
            ".env.production",
            "target/a",
            ".git/config",
            "secret.pem",
            "nested/.aws/config",
            "custom-cache/a",
        ] {
            assert!(excluded(
                &root.join(name),
                root,
                Path::new("/project/custom-cache")
            ));
        }
        assert!(!excluded(
            Path::new("/project/.cargo/config.toml"),
            root,
            Path::new("/project/custom-cache")
        ));
        assert!(!excluded(
            Path::new("/project/src/target/mod.rs"),
            root,
            Path::new("/project/custom-cache")
        ));
    }
}
