use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use cargo_metadata::{Metadata, MetadataCommand, Package};

use crate::{cli::Cli, config, process};

#[derive(Debug)]
pub struct Project {
    pub root: PathBuf,
    pub manifest: PathBuf,
    pub target_dir: PathBuf,
    pub package: Package,
    pub bins: Vec<String>,
    pub inputs: BTreeSet<PathBuf>,
    pub id: String,
}

impl Project {
    pub fn discover(cli: &Cli) -> Result<Self> {
        let metadata = metadata(cli.manifest_path.as_deref(), cli.verbose)?;
        let manifest = locate_manifest(cli)?;
        let package =
            select_package(&metadata, &manifest, cli.package.as_deref())?
                .clone();
        let bins = select_bins(&package, cli)?;
        let root = metadata
            .workspace_root
            .as_std_path()
            .canonicalize()
            .context("canonicalize workspace root")?;
        let mut inputs = BTreeSet::new();
        for member in &metadata.packages {
            let manifest = member.manifest_path.as_std_path();
            validate_manifest(manifest, &root, &mut inputs)?;
            for dependency in &member.dependencies {
                if let Some(path) = &dependency.path {
                    validate_manifest(
                        &path.join("Cargo.toml").into_std_path_buf(),
                        &root,
                        &mut inputs,
                    )?;
                }
            }
            for target in &member.targets {
                let source =
                    target.src_path.as_std_path().canonicalize().with_context(
                        || format!("read target source {}", target.src_path),
                    )?;
                ensure!(
                    source.starts_with(&root),
                    "target source outside workspace is unsupported: {}",
                    source.display()
                );
                inputs.insert(source);
            }
        }
        validate_manifest(&root.join("Cargo.toml"), &root, &mut inputs)?;
        let manifest = package.manifest_path.as_std_path().canonicalize()?;
        let id = project_id(&root);
        Ok(Self {
            root,
            manifest,
            target_dir: metadata.target_directory.into_std_path_buf(),
            package,
            bins,
            inputs,
            id,
        })
    }
}

pub fn metadata(manifest: Option<&Path>, verbose: bool) -> Result<Metadata> {
    let mut command = MetadataCommand::new();
    command.cargo_path(process::cargo()).no_deps();
    if let Some(path) = manifest {
        command.manifest_path(path);
    }
    process::show(&command.cargo_command(), verbose);
    command.exec().context("discover Cargo workspace")
}

fn locate_manifest(cli: &Cli) -> Result<PathBuf> {
    if let Some(path) = &cli.manifest_path {
        return path.canonicalize().context("resolve --manifest-path");
    }
    let output = process::output(
        Command::new(process::cargo())
            .args(["locate-project", "--message-format=plain"]),
        cli.verbose,
    )?;
    // Cargo metadata itself requires UTF-8 paths; diagnose this boundary explicitly.
    let path = String::from_utf8(output.stdout)
        .context("Cargo manifest path is not UTF-8")?;
    Path::new(path.trim_end())
        .canonicalize()
        .context("resolve Cargo manifest")
}

fn select_package<'a>(
    metadata: &'a Metadata,
    manifest: &Path,
    spec: Option<&str>,
) -> Result<&'a Package> {
    let members: Vec<_> = metadata
        .packages
        .iter()
        .filter(|p| metadata.workspace_members.contains(&p.id))
        .collect();
    if let Some(spec) = spec {
        let matches: Vec<_> = members
            .iter()
            .copied()
            .filter(|p| {
                spec == p.name.as_str()
                    || spec == format!("{}@{}", p.name, p.version)
                    || spec == format!("{}:{}", p.name, p.version)
                    || spec == p.id.repr
            })
            .collect();
        ensure!(
            matches.len() == 1,
            "package {spec:?} does not uniquely identify a workspace package; use name@version"
        );
        return Ok(matches[0]);
    }
    if let Some(package) = members
        .iter()
        .find(|p| p.manifest_path.as_std_path() == manifest)
    {
        return Ok(package);
    }
    let defaults: Vec<_> = members
        .iter()
        .copied()
        .filter(|p| metadata.workspace_default_members.contains(&p.id))
        .collect();
    if defaults.len() == 1 {
        return Ok(defaults[0]);
    }
    if members.len() == 1 {
        return Ok(members[0]);
    }
    bail!("ambiguous virtual workspace; select a package with --package")
}

fn enabled_features(package: &Package, cli: &Cli) -> BTreeSet<String> {
    let mut enabled = BTreeSet::new();
    let mut pending: Vec<_> = cli
        .features
        .iter()
        .flat_map(|s| s.split([',', ' ']))
        .filter(|s| !s.is_empty())
        .map(|s| {
            s.strip_prefix(&format!("{}/", package.name))
                .unwrap_or(s)
                .to_owned()
        })
        .collect();
    if !cli.no_default_features {
        pending.push("default".into());
    }
    if cli.all_features {
        pending.extend(package.features.keys().cloned());
    }
    while let Some(feature) = pending.pop() {
        if !enabled.insert(feature.clone()) {
            continue;
        }
        if let Some(children) = package.features.get(&feature) {
            pending.extend(children.iter().cloned());
        }
        if let Some((dependency, _)) = feature.split_once('/')
            && !dependency.ends_with('?')
        {
            pending.push(dependency.to_owned());
        }
    }
    enabled
}

fn select_bins(package: &Package, cli: &Cli) -> Result<Vec<String>> {
    let features = enabled_features(package, cli);
    let mut bins = BTreeSet::new();
    for target in package.targets.iter().filter(|t| t.is_bin()) {
        let explicit = cli.bin.contains(&target.name);
        if !cli.bin.is_empty() && !explicit {
            continue;
        }
        let missing: Vec<_> = target
            .required_features
            .iter()
            .filter(|f| !features.contains(*f))
            .collect();
        ensure!(
            !explicit || missing.is_empty(),
            "binary {} requires features: {missing:?}",
            target.name
        );
        if missing.is_empty() {
            config::validate_word(&target.name, "binary name")?;
            ensure!(
                !target.name.contains('/')
                    && !target.name.contains('\\')
                    && target.name != "."
                    && target.name != "..",
                "unsafe binary name {:?}",
                target.name
            );
            bins.insert(target.name.clone());
        }
    }
    for name in &cli.bin {
        ensure!(bins.contains(name), "unknown or ineligible binary {name:?}");
    }
    ensure!(
        !bins.is_empty(),
        "selected package has no eligible binaries"
    );
    Ok(bins.into_iter().collect())
}

/// Inspect path edges without resolving registry dependencies or changing locks.
fn validate_manifest(
    manifest: &Path,
    root: &Path,
    inputs: &mut BTreeSet<PathBuf>,
) -> Result<()> {
    let manifest = manifest
        .canonicalize()
        .with_context(|| format!("resolve manifest {}", manifest.display()))?;
    ensure!(
        manifest.starts_with(root),
        "local path dependency outside synchronized workspace is unsupported in V1: {}",
        manifest.display()
    );
    if !inputs.insert(manifest.clone()) {
        return Ok(());
    }
    let value: toml::Value = toml::from_str(&fs::read_to_string(&manifest)?)?;
    let parent = manifest.parent().context("manifest has no parent")?;
    let mut paths = Vec::new();
    collect_dependency_paths(&value, &mut paths);
    for path in paths {
        validate_manifest(&parent.join(path).join("Cargo.toml"), root, inputs)?;
    }
    Ok(())
}

fn collect_dependency_paths(value: &toml::Value, paths: &mut Vec<PathBuf>) {
    let Some(table) = value.as_table() else {
        return;
    };
    for (key, value) in table {
        match key.as_str() {
            "dependencies" | "dev-dependencies" | "build-dependencies"
            | "replace" => push_paths(value, paths),
            "patch" => {
                for registry in values(value) {
                    push_paths(registry, paths);
                }
            }
            "target" => {
                for target in values(value) {
                    collect_dependency_paths(target, paths);
                }
            }
            "workspace" => collect_dependency_paths(value, paths),
            _ => {}
        }
    }
}

/// The `path` of each entry in a dependency table.
fn push_paths(dependencies: &toml::Value, paths: &mut Vec<PathBuf>) {
    paths.extend(
        values(dependencies)
            .filter_map(|entry| entry.get("path")?.as_str())
            .map(PathBuf::from),
    );
}

/// The values of a TOML table, or nothing for any other value.
fn values(value: &toml::Value) -> impl Iterator<Item = &toml::Value> {
    value.as_table().into_iter().flat_map(toml::Table::values)
}

/// Fixed FNV-1a, independent of Rust's unspecified default hash algorithm.
pub fn project_id(root: &Path) -> String {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in root.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("project-{hash:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_stable_and_path_specific() {
        assert_eq!(
            project_id(Path::new("/a/app")),
            project_id(Path::new("/a/app"))
        );
        assert_ne!(
            project_id(Path::new("/a/app")),
            project_id(Path::new("/b/app"))
        );
        assert!(
            project_id(Path::new("/a/evil ;'"))
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-')
        );
    }

    #[test]
    fn recursive_path_dependencies_cannot_escape() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        fs::create_dir(&root).unwrap();
        fs::write(dir.path().join("Cargo.toml"), "[package]\nname='external'")
            .unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[target.'cfg(unix)'.dependencies]\nexternal={path='..'}",
        )
        .unwrap();
        let error = validate_manifest(
            &root.join("Cargo.toml"),
            &root,
            &mut BTreeSet::new(),
        )
        .unwrap_err();
        assert!(error.to_string().contains("outside synchronized workspace"));
    }

    #[test]
    fn dependency_paths_include_every_manifest_section() {
        let manifest: toml::Value = toml::from_str(
            "[dependencies]\na={path='a'}\nreg='1'\n\
             [build-dependencies]\nb={path='b'}\n\
             [target.'cfg(unix)'.dev-dependencies]\nc={path='c'}\n\
             [patch.crates-io]\nd={path='d'}\n\
             [workspace.dependencies]\ne={path='e'}\n",
        )
        .unwrap();
        let mut paths = Vec::new();
        collect_dependency_paths(&manifest, &mut paths);
        paths.sort();
        assert_eq!(paths, ["a", "b", "c", "d", "e"].map(PathBuf::from));
    }
}
