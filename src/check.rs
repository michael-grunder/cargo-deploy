use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
};

use anyhow::{Context, Result, ensure};

use crate::{
    config::{self, Config},
    output::{self, Status, status},
    process, remote,
};

pub fn run(
    config: &Config,
    selected: &BTreeSet<String>,
    verbose: bool,
) -> Result<()> {
    ensure!(!selected.is_empty(), "no deployment hosts selected");
    let mut checks: BTreeMap<(String, Option<PathBuf>), Vec<String>> =
        BTreeMap::new();
    let mut builders = BTreeSet::new();
    for name in selected {
        let destination = &config.hosts[name];
        let host = destination.host.as_deref().unwrap_or(name);
        let directory = destination
            .install_dir
            .as_ref()
            .unwrap_or(&config.defaults.install_dir);
        if host == "local" {
            accessible(&config::local_path(directory)?)?;
        } else {
            checks
                .entry((host.into(), destination.identity_file.clone()))
                .or_default()
                .push(directory_check(directory)?);
        }
        builders.insert(&destination.builder);
    }
    let mut needs_transfer = false;
    for name in builders {
        let builder = &config.builders[name];
        let program =
            builder.command.as_ref().map_or("cargo", |c| c[0].as_str());
        if builder.host == "local" {
            available(&process::cargo())?;
            if program != "cargo" {
                available(OsStr::new(program))?;
            }
            process::output(
                Command::new(process::cargo()).arg("--version"),
                verbose,
            )?;
            if let Some(target) = &builder.target {
                let result = process::output(
                    Command::new("rustc").args([
                        "--print",
                        "target-libdir",
                        "--target",
                        target,
                    ]),
                    verbose,
                )?;
                let path = String::from_utf8(result.stdout)?;
                ensure!(
                    has_core(Path::new(path.trim())),
                    "local Rust target {target} is not installed"
                );
            }
            status(Status::Ok, name, "local builder prerequisites");
        } else {
            needs_transfer = true;
            let scripts = checks
                .entry((builder.host.clone(), builder.identity_file.clone()))
                .or_default();
            scripts.push(format!("command -v cargo >/dev/null; command -v {} >/dev/null; command -v rsync >/dev/null; rsync --protect-args --version", remote::quote(program)));
            scripts.push(directory_check(
                builder
                    .build_dir
                    .as_ref()
                    .unwrap_or(&config.defaults.build_dir),
            )?);
            if let Some(target) = &builder.target {
                scripts.push(format!("lib=$(rustc --print target-libdir --target {}); found=false; for file in \"$lib\"/libcore-*.rlib; do if test -f \"$file\"; then found=true; fi; done; if test \"$found\" != true; then echo {} >&2; exit 1; fi", remote::quote(target), remote::quote(&format!("Rust target {target} is not installed"))));
            }
        }
    }
    if !checks.is_empty() {
        available(OsStr::new("ssh"))?;
    }
    if needs_transfer {
        available(OsStr::new("scp"))?;
        available(OsStr::new("rsync"))?;
        process::output(
            Command::new("rsync").args(["--protect-args", "--version"]),
            verbose,
        )?;
    }
    run_remote_checks(checks, verbose)
}

fn run_remote_checks(
    checks: BTreeMap<(String, Option<PathBuf>), Vec<String>>,
    verbose: bool,
) -> Result<()> {
    let checks: Vec<_> = checks.into_iter().collect();
    let mut failures = 0;
    for chunk in checks.chunks(8) {
        thread::scope(|scope| {
            let workers: Vec<_> = chunk
                .iter()
                .map(|((host, identity), scripts)| {
                    scope.spawn(move || {
                        remote::run(
                            host,
                            identity.as_deref(),
                            &format!(
                                "set -eu; {} {}",
                                remote::CARGO_PATH,
                                scripts.join("; ")
                            ),
                            verbose,
                        )
                    })
                })
                .collect();
            for (((host, _), _), worker) in chunk.iter().zip(workers) {
                match worker.join().unwrap_or_else(|_| {
                    Err(anyhow::anyhow!("check worker panicked"))
                }) {
                    Ok(_) => {
                        status(
                            Status::Ok,
                            host,
                            "connectivity and prerequisites",
                        );
                    }
                    Err(error) => {
                        failures += 1;
                        status(Status::Fail, host, &format!("{error:#}"));
                    }
                }
            }
        });
    }
    ensure!(failures == 0, "{failures} environment checks failed");
    output::heading("Environment checks passed");
    Ok(())
}

fn has_core(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with("libcore-") && name.ends_with(".rlib")
        })
    })
}

fn available(program: &OsStr) -> Result<()> {
    let path = Path::new(program);
    let found = if path.components().count() > 1 {
        is_executable(path)
    } else {
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .any(|directory| is_executable(&directory.join(path)))
    };
    ensure!(found, "required executable not found: {}", path.display());
    Ok(())
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|metadata| {
            metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
        })
    }
    #[cfg(not(unix))]
    path.is_file()
}

fn accessible(directory: &Path) -> Result<()> {
    let absolute = std::path::absolute(directory)?;
    let parent = absolute
        .ancestors()
        .find(|path| path.exists())
        .context("no existing destination ancestor")?;
    ensure!(
        parent.is_dir(),
        "destination ancestor is not a directory: {}",
        parent.display()
    );
    // Probe effective permissions and ACLs, removing the file immediately.
    tempfile::Builder::new()
        .prefix(".cargo-deploy-check-")
        .tempfile_in(parent)
        .with_context(|| {
            format!("destination is not writable: {}", directory.display())
        })?
        .close()?;
    Ok(())
}

fn directory_check(directory: &Path) -> Result<String> {
    Ok(format!(
        "dir={}; while test ! -e \"$dir\"; do dir=$(dirname \"$dir\"); done; test -d \"$dir\"; test -w \"$dir\"; test -x \"$dir\"",
        remote::path(directory)?
    ))
}
