use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail, ensure};
use toml_edit::{DocumentMut, Item, Table, TableLike, Value, value};

use crate::{
    cli::{Add, AddLocal},
    config::{self, Config},
    output::{self, Status},
    process,
    remote::{self, Remote},
};

#[derive(Debug)]
struct Machine {
    os: String,
    arch: String,
    target: Option<String>,
    cargo: bool,
}

pub fn run(options: &Add, path: &Path, verbose: bool) -> Result<()> {
    ensure!(
        options.name.is_none() || options.ssh_hosts.len() == 1,
        "--name can only be used when adding one SSH host"
    );
    let (_, config) = load(path)?;
    // Validate the whole batch before contacting or saving any host.
    for host in &options.ssh_hosts {
        config::validate_host(host)?;
        ensure!(
            host != remote::LOCAL,
            "add expects SSH hosts; use cargo deploy add-local for this machine"
        );
        let name = options.name.as_deref().unwrap_or(host);
        config::validate_word(name, "destination name")?;
        // An existing destination is skipped with a warning below, so its
        // builder-name collision must not fail the whole batch.
        let skipped = !options.force && config.hosts.contains_key(name);
        if !skipped {
            validate_add(
                &config,
                name,
                options.builder.as_deref(),
                options.force,
            )?;
        }
    }
    let identity = options
        .identity_file
        .as_deref()
        .map(|path| {
            std::path::absolute(config::local_path(path)?)
                .context("resolve identity-file")
        })
        .transpose()?;
    if let Some(identity) = &identity {
        ensure!(
            identity
                .to_str()
                .is_some_and(|path| !path.chars().any(char::is_control)),
            "identity-file must be a UTF-8 path without control characters"
        );
    }
    let mut seen = BTreeSet::new();
    for host in &options.ssh_hosts {
        if !seen.insert(host) {
            output::status(
                Status::Skip,
                host,
                "Repeated host; already processed",
            );
            continue;
        }
        let registration = Registration {
            host,
            name: options.name.as_deref().unwrap_or(host),
            identity: identity.as_deref(),
            builder: options.builder.as_deref(),
            force: options.force,
        };
        if skip_existing(&config, &registration) {
            continue;
        }
        output::status(Status::Check, host, "Checking SSH connectivity...");
        let Some(machine) = probe(host, identity.as_deref(), verbose)? else {
            continue;
        };
        describe(host, &machine);
        if !save_remote(path, &registration, &machine)? {
            continue;
        }
        output::status(
            Status::Added,
            registration.name,
            &format!(
                "Using builder {:?}; saved to {}",
                registration.builder.unwrap_or(registration.name),
                path.display()
            ),
        );
        if options.builder.is_none() {
            warn_prerequisites(host, &machine);
        }
    }
    Ok(())
}

fn describe(host: &str, machine: &Machine) {
    output::status(
        Status::Ok,
        host,
        &format!(
            "Detected: {} {} (Rust target: {})",
            machine.os,
            machine.arch,
            machine
                .target
                .as_deref()
                .unwrap_or("native; rustc unavailable")
        ),
    );
}

fn warn_prerequisites(host: &str, machine: &Machine) {
    if !machine.cargo || machine.target.is_none() {
        output::warning(&format!(
            "Build prerequisite missing on {host}: install a working Rust/Cargo toolchain before deploying. Run cargo deploy --check to verify readiness."
        ));
    }
}

pub fn run_local(options: &AddLocal, path: &Path, verbose: bool) -> Result<()> {
    let (input, _) = load(path)?;
    // Reject conflicts and invalid roots before probing or creating files.
    update_local(input.as_deref().unwrap_or(""), options)?;
    output::status(Status::Check, remote::LOCAL, "Checking local toolchain...");
    let machine = probe_local(verbose)?;
    describe(remote::LOCAL, &machine);
    save(path, |input, _| update_local(input, options).map(Some))?;
    output::status(
        Status::Added,
        remote::LOCAL,
        &format!("Enabled Cargo installation; saved to {}", path.display()),
    );
    warn_prerequisites(remote::LOCAL, &machine);
    Ok(())
}

fn update_local(input: &str, options: &AddLocal) -> Result<String> {
    let mut document: DocumentMut =
        input.parse().context("parse editable configuration")?;
    let local = document
        .entry("local")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .context("local is not a table")?;
    set_value(local, "enabled", true.into());
    if let Some(root) = &options.root {
        set_value(
            local,
            "root",
            root.to_str().context("root is not UTF-8")?.into(),
        );
    }
    let output = document.to_string();
    Config::parse(&output, Path::new("updated configuration"))?;
    Ok(output)
}

/// Preserve comments attached to settings when enabling or overriding them.
fn set_value(table: &mut dyn TableLike, key: &str, mut value: Value) {
    if let Some(current) = table.get_mut(key).and_then(Item::as_value_mut) {
        *value.decor_mut() = current.decor().clone();
        *current = value;
    } else {
        table.insert(key, Item::Value(value));
    }
}

fn probe_local(verbose: bool) -> Result<Machine> {
    let os = process::output(Command::new("uname").arg("-s"), verbose)?;
    let arch = process::output(Command::new("uname").arg("-m"), verbose)?;
    let rustc = optional_tool(Command::new("rustc").arg("-vV"), verbose)?;
    let cargo = optional_tool(
        Command::new(process::cargo()).arg("--version"),
        verbose,
    )?;
    parse_probe(&format!(
        "cargo-ssh-deploy-os={}\ncargo-ssh-deploy-arch={}\n{}\ncargo-ssh-deploy-cargo={}\n",
        String::from_utf8(os.stdout)?.trim(),
        String::from_utf8(arch.stdout)?.trim(),
        rustc.as_deref().unwrap_or(""),
        if cargo.is_some() { "yes" } else { "no" }
    )).context("detect local platform")
}

fn optional_tool(
    command: &mut Command,
    verbose: bool,
) -> Result<Option<String>> {
    match process::output(command, verbose) {
        Ok(output) => Ok(Some(
            String::from_utf8(output.stdout)
                .context("toolchain response is not UTF-8")?,
        )),
        Err(error) => {
            output::warning(&format!("Local toolchain probe: {error:#}"));
            Ok(None)
        }
    }
}

fn probe(
    host: &str,
    identity: Option<&Path>,
    verbose: bool,
) -> Result<Option<Machine>> {
    let script = format!(
        "set -eu; {} printf 'cargo-ssh-deploy-os='; uname -s; printf 'cargo-ssh-deploy-arch='; uname -m; if info=$(rustc -vV 2>/dev/null); then printf '%s\\n' \"$info\"; fi; if cargo --version >/dev/null 2>&1; then echo cargo-ssh-deploy-cargo=yes; else echo cargo-ssh-deploy-cargo=no; fi",
        remote::CARGO_PATH
    );
    let remote = Remote {
        host: host.to_owned(),
        identity_file: identity.map(Path::to_path_buf),
    };
    let mut command = remote.command(&script)?;
    process::show(&command, verbose);
    let result = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("start SSH probe for {host}"))?;
    // OpenSSH reserves 255 for connection/authentication errors. A failed
    // remote probe or invalid response remains an error, not an offline host.
    if result.status.code() == Some(255) {
        output::status(
            Status::Skip,
            host,
            &format!(
                "SSH connection failed: {}",
                String::from_utf8_lossy(&result.stderr).trim()
            ),
        );
        return Ok(None);
    }
    ensure!(
        result.status.success(),
        "SSH probe for {host} exited with {}\n{}{}",
        result.status,
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    let response = String::from_utf8(result.stdout)
        .with_context(|| format!("SSH response from {host} is not UTF-8"))?;
    parse_probe(&response)
        .map(Some)
        .with_context(|| format!("detect platform on {host}"))
}

fn parse_probe(output: &str) -> Result<Machine> {
    let field = |prefix: &str| -> Result<Option<&str>> {
        let mut matches =
            output.lines().filter_map(|line| line.strip_prefix(prefix));
        let result = matches.next().map(str::trim);
        ensure!(matches.next().is_none(), "duplicate probe field {prefix}");
        Ok(result)
    };
    let os = field("cargo-ssh-deploy-os=")?
        .context("missing OS in platform response")?;
    ensure!(
        matches!(os, "Linux" | "Darwin"),
        "unsupported OS {os:?}; expected Linux or Darwin"
    );
    let arch = field("cargo-ssh-deploy-arch=")?
        .context("missing architecture in platform response")?;
    ensure!(
        !arch.is_empty()
            && arch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
        "invalid architecture {arch:?}"
    );
    let target = field("host: ")?;
    if let Some(target) = target {
        ensure!(
            !target.is_empty()
                && target
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
            "invalid Rust host triple {target:?}"
        );
    }
    let cargo = match field("cargo-ssh-deploy-cargo=")? {
        Some("yes") => true,
        Some("no") => false,
        _ => bail!("missing Cargo availability in platform response"),
    };
    Ok(Machine {
        os: os.into(),
        arch: arch.into(),
        target: target.map(str::to_owned),
        cargo,
    })
}

/// Load configuration for editing; a missing file is an empty configuration.
fn load(path: &Path) -> Result<(Option<String>, Config)> {
    let input = match fs::read_to_string(path) {
        Ok(input) => Some(input),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => {
            return Err(error).with_context(|| {
                format!("read configuration {}", path.display())
            });
        }
    };
    let config = Config::parse(input.as_deref().unwrap_or(""), path)?;
    Ok((input, config))
}

fn validate_add(
    config: &Config,
    name: &str,
    builder: Option<&str>,
    force: bool,
) -> Result<()> {
    ensure!(
        !config.local.enabled || name != remote::LOCAL,
        "the name 'local' is reserved for Cargo installation"
    );
    if let Some(builder) = builder {
        ensure!(
            !config.local.enabled || builder != remote::LOCAL,
            "the implicit local builder is reserved for Cargo installation"
        );
        ensure!(
            config.builders.contains_key(builder),
            "unknown builder {builder:?}"
        );
    } else {
        ensure!(
            force || !config.builders.contains_key(name),
            "builder {name:?} already exists; use --builder {name:?}, --force, or choose --name"
        );
    }
    Ok(())
}

struct Registration<'a> {
    host: &'a str,
    name: &'a str,
    identity: Option<&'a Path>,
    builder: Option<&'a str>,
    force: bool,
}

fn skip_existing(config: &Config, registration: &Registration<'_>) -> bool {
    if registration.force || !config.hosts.contains_key(registration.name) {
        return false;
    }
    output::warning(&format!(
        "host {:?} already exists; skipping (use --force to replace it)",
        registration.name
    ));
    true
}

fn update(
    input: &str,
    registration: &Registration<'_>,
    machine: &Machine,
) -> Result<String> {
    let Registration {
        host,
        name,
        identity,
        builder,
        force: _,
    } = *registration;
    let mut document: DocumentMut =
        input.parse().context("parse editable configuration")?;
    let mut destination = Table::new();
    destination.insert("host", value(host));
    if let Some(identity) = identity {
        destination.insert(
            "identity-file",
            value(identity.to_str().context("identity-file is not UTF-8")?),
        );
    }
    if builder.is_none() {
        let mut native = destination.clone();
        if let Some(target) = &machine.target {
            native.insert("target", value(target));
        }
        insert(&mut document, "builders", name, native)?;
    }
    destination.insert("builder", value(builder.unwrap_or(name)));
    insert(&mut document, "hosts", name, destination)?;
    let output = document.to_string();
    Config::parse(&output, Path::new("updated configuration"))?;
    Ok(output)
}

fn insert(
    document: &mut DocumentMut,
    section: &str,
    name: &str,
    table: Table,
) -> Result<()> {
    document
        .entry(section)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .with_context(|| format!("{section} is not a table"))?
        .insert(name, Item::Table(table));
    Ok(())
}

fn save_remote(
    path: &Path,
    registration: &Registration<'_>,
    machine: &Machine,
) -> Result<bool> {
    save(path, |input, config| {
        // Recheck under the configuration lock: another invocation may
        // have registered this destination while the SSH probe ran.
        if skip_existing(config, registration) {
            return Ok(None);
        }
        validate_add(
            config,
            registration.name,
            registration.builder,
            registration.force,
        )?;
        update(input, registration, machine).map(Some)
    })
}

fn save(
    path: &Path,
    update: impl FnOnce(&str, &Config) -> Result<Option<String>>,
) -> Result<bool> {
    let path = writable_path(path)?;
    let parent = path.parent().context("configuration has no parent")?;
    let mut lock_name = path
        .file_name()
        .context("configuration has no filename")?
        .to_os_string();
    lock_name.push(".lock");
    let mut open = OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let lock = open
        .open(parent.join(lock_name))
        .context("open configuration lock")?;
    // The sidecar inode stays in place so concurrent atomic renames share a lock.
    lock.lock().context("lock configuration for update")?;
    let (input, config) = load(&path)?;
    let Some(output) = update(input.as_deref().unwrap_or(""), &config)? else {
        return Ok(false);
    };
    let mut temporary = tempfile::Builder::new()
        .prefix(".cargo-ssh-deploy-config-")
        .tempfile_in(parent)?;
    temporary.write_all(output.as_bytes())?;
    if input.is_some() {
        temporary
            .as_file()
            .set_permissions(fs::metadata(&path)?.permissions())?;
    }
    temporary.as_file().sync_all()?;
    ensure!(
        load(&path)?.0 == input,
        "configuration changed while updating; retry add"
    );
    if input.is_some() {
        temporary.persist(&path).map_err(|error| error.error)?;
    } else {
        temporary
            .persist_noclobber(&path)
            .map_err(|error| error.error)?;
    }
    Ok(true)
}

fn writable_path(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    match fs::symlink_metadata(&absolute) {
        Ok(_) => absolute
            .canonicalize()
            .context("resolve configuration path"),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let parent =
                absolute.parent().context("configuration has no parent")?;
            fs::create_dir_all(parent).with_context(|| {
                format!("create configuration directory {}", parent.display())
            })?;
            Ok(parent.canonicalize()?.join(
                absolute
                    .file_name()
                    .context("configuration has no filename")?,
            ))
        }
        Err(error) => Err(error).context("inspect configuration path"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_duplicate_additions_save_only_one_registration() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let barrier = std::sync::Barrier::new(2);
        let machine = Machine {
            os: "Linux".into(),
            arch: "x86_64".into(),
            target: None,
            cargo: false,
        };
        let saved = std::thread::scope(|scope| {
            let jobs: Vec<_> = ["first", "second"]
                .into_iter()
                .map(|host| {
                    let path = &path;
                    let barrier = &barrier;
                    let machine = &machine;
                    scope.spawn(move || {
                        let registration = Registration {
                            host,
                            name: "shared",
                            identity: None,
                            builder: None,
                            force: false,
                        };
                        barrier.wait();
                        save_remote(path, &registration, machine).unwrap()
                    })
                })
                .collect();
            jobs.into_iter()
                .map(|job| job.join().unwrap())
                .filter(|saved| *saved)
                .count()
        });
        assert_eq!(saved, 1);
        let (input, config) = load(&path).unwrap();
        assert_eq!(config.hosts.len(), 1);
        assert_eq!(config.builders.len(), 1);
        let registration = Registration {
            host: "third",
            name: "shared",
            identity: None,
            builder: None,
            force: false,
        };
        assert!(!save_remote(&path, &registration, &machine).unwrap());
        assert_eq!(load(&path).unwrap().0, input);
    }

    #[test]
    fn concurrent_additions_preserve_inline_tables_comments_and_old_inode() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let original = "# configuration\n\nbuilders = {} # build machines\nhosts = {} # destinations\n";
        fs::write(&path, original).unwrap();
        let old = fs::File::open(&path).unwrap();
        let barrier = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                save(&path, |input, _| {
                    update_local(input, &AddLocal { root: None }).map(Some)
                })
                .unwrap();
            });
            for name in ["one", "two"] {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    let registration = Registration {
                        host: name,
                        name,
                        identity: None,
                        builder: None,
                        force: false,
                    };
                    let machine = Machine {
                        os: "Linux".into(),
                        arch: "x86_64".into(),
                        target: None,
                        cargo: false,
                    };
                    barrier.wait();
                    save_remote(path, &registration, &machine).unwrap();
                });
            }
        });
        let (text, config) = load(&path).unwrap();
        assert_eq!(config.hosts.len(), 3);
        assert_eq!(config.builders.len(), 3);
        assert!(config.local.enabled);
        let text = text.unwrap();
        for comment in ["# configuration", "# build machines", "# destinations"]
        {
            assert!(text.contains(comment));
        }
        assert_eq!(std::io::read_to_string(old).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn updating_a_symlink_preserves_the_link_and_file_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("actual.toml");
        let link = directory.path().join("config.toml");
        fs::write(&path, "# keep\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&path, &link).unwrap();
        let registration = Registration {
            host: "m4",
            name: "m4",
            identity: None,
            builder: None,
            force: false,
        };
        let machine = Machine {
            os: "Darwin".into(),
            arch: "arm64".into(),
            target: Some("aarch64-apple-darwin".into()),
            cargo: true,
        };
        save_remote(&link, &registration, &machine).unwrap();
        save(&link, |input, _| {
            update_local(input, &AddLocal { root: None }).map(Some)
        })
        .unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(load(&path).unwrap().1.hosts.contains_key("m4"));
        assert!(load(&path).unwrap().1.local.enabled);
    }

    #[test]
    fn local_overrides_preserve_attached_comments() {
        let input = "[local]\nenabled = false # enable me\nroot = '~/old' # installation root\n";
        let output = update_local(
            input,
            &AddLocal {
                root: Some("~/new".into()),
            },
        )
        .unwrap();
        assert!(output.contains("true # enable me"));
        assert!(output.contains("# installation root"));
        let config = Config::parse(&output, Path::new("test.toml")).unwrap();
        assert!(config.local.enabled);
        assert_eq!(config.local.root, Path::new("~/new"));
    }

    #[test]
    fn detects_native_targets_without_guessing_linux_libc() {
        for (os, arch, target) in [
            ("Linux", "aarch64", "aarch64-unknown-linux-musl"),
            ("Darwin", "arm64", "aarch64-apple-darwin"),
        ] {
            let machine = parse_probe(&format!("banner\ncargo-ssh-deploy-os={os}\ncargo-ssh-deploy-arch={arch}\nrustc 1.100\nhost: {target}\ncargo-ssh-deploy-cargo=yes\n")).unwrap();
            assert_eq!(machine.target.as_deref(), Some(target));
            assert_eq!(machine.arch, arch);
        }
        let missing = parse_probe("cargo-ssh-deploy-os=Linux\ncargo-ssh-deploy-arch=x86_64\ncargo-ssh-deploy-cargo=no\n").unwrap();
        assert_eq!(missing.target, None);
        assert!(!missing.cargo);
        assert!(parse_probe("cargo-ssh-deploy-os=Windows\ncargo-ssh-deploy-arch=AMD64\ncargo-ssh-deploy-cargo=no\n").is_err());
        assert!(parse_probe("cargo-ssh-deploy-os=Linux\ncargo-ssh-deploy-arch=\ncargo-ssh-deploy-cargo=yes\n").is_err());
    }
}
