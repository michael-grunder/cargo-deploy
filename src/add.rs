use std::{
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use toml_edit::{DocumentMut, Item, Table, value};

use crate::{
    cli::Add,
    config::{self, Config},
    output::{self, Status},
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
    config::validate_host(&options.ssh_host)?;
    ensure!(
        options.ssh_host != remote::LOCAL,
        "add expects an SSH host; configure host = 'local' manually for local builds"
    );
    let name = options.name.as_deref().unwrap_or(&options.ssh_host);
    config::validate_word(name, "destination name")?;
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
    let (_, config) = load(path)?;
    validate_add(&config, name, options.builder.as_deref())?;
    output::status(
        Status::Check,
        &options.ssh_host,
        "Checking SSH connectivity...",
    );
    let machine = probe(&options.ssh_host, identity.as_deref(), verbose)?;
    output::status(
        Status::Ok,
        &options.ssh_host,
        &format!(
            "Connected: {} {} (Rust target: {})",
            machine.os,
            machine.arch,
            machine
                .target
                .as_deref()
                .unwrap_or("native; rustc unavailable")
        ),
    );
    save(path, options, name, identity.as_deref(), &machine)?;
    let builder = options.builder.as_deref().unwrap_or(name);
    output::status(
        Status::Added,
        name,
        &format!("Using builder {builder:?}; saved to {}", path.display()),
    );
    if options.builder.is_none() && (!machine.cargo || machine.target.is_none())
    {
        output::warning(&format!(
            "Build prerequisite missing on {}: install a working Rust/Cargo toolchain before deploying. Run cargo deploy --check to verify readiness.",
            options.ssh_host
        ));
    }
    Ok(())
}

fn probe(
    host: &str,
    identity: Option<&Path>,
    verbose: bool,
) -> Result<Machine> {
    let script = format!(
        "set -eu; {} printf 'cargo-ssh-deploy-os='; uname -s; printf 'cargo-ssh-deploy-arch='; uname -m; if info=$(rustc -vV 2>/dev/null); then printf '%s\\n' \"$info\"; fi; if cargo --version >/dev/null 2>&1; then echo cargo-ssh-deploy-cargo=yes; else echo cargo-ssh-deploy-cargo=no; fi",
        remote::CARGO_PATH
    );
    let remote = Remote {
        host: host.to_owned(),
        identity_file: identity.map(Path::to_path_buf),
    };
    parse_probe(&remote.run(&script, verbose)?)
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
    let os =
        field("cargo-ssh-deploy-os=")?.context("missing OS in SSH response")?;
    ensure!(
        matches!(os, "Linux" | "Darwin"),
        "unsupported remote OS {os:?}; expected Linux or Darwin"
    );
    let arch = field("cargo-ssh-deploy-arch=")?
        .context("missing architecture in SSH response")?;
    ensure!(
        !arch.is_empty()
            && arch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
        "invalid remote architecture {arch:?}"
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
        _ => bail!("missing Cargo availability in SSH response"),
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
) -> Result<()> {
    ensure!(
        !config.hosts.contains_key(name),
        "host {name:?} already exists; choose --name or edit the configuration"
    );
    if let Some(builder) = builder {
        ensure!(
            config.builders.contains_key(builder),
            "unknown builder {builder:?}"
        );
    } else {
        ensure!(
            !config.builders.contains_key(name),
            "builder {name:?} already exists; use --builder {name:?} or choose --name"
        );
    }
    Ok(())
}

fn update(
    input: &str,
    options: &Add,
    name: &str,
    identity: Option<&Path>,
    machine: &Machine,
) -> Result<String> {
    let mut document: DocumentMut =
        input.parse().context("parse editable configuration")?;
    let mut destination = Table::new();
    destination.insert("host", value(&options.ssh_host));
    if let Some(identity) = identity {
        destination.insert(
            "identity-file",
            value(identity.to_str().context("identity-file is not UTF-8")?),
        );
    }
    if options.builder.is_none() {
        let mut builder = destination.clone();
        if let Some(target) = &machine.target {
            builder.insert("target", value(target));
        }
        insert(&mut document, "builders", name, builder)?;
    }
    destination
        .insert("builder", value(options.builder.as_deref().unwrap_or(name)));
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

fn save(
    path: &Path,
    options: &Add,
    name: &str,
    identity: Option<&Path>,
    machine: &Machine,
) -> Result<()> {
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
    validate_add(&config, name, options.builder.as_deref())?;
    let output = update(
        input.as_deref().unwrap_or(""),
        options,
        name,
        identity,
        machine,
    )?;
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
    Ok(())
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
    fn concurrent_additions_preserve_inline_tables_comments_and_old_inode() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let original = "# configuration\n\nbuilders = {} # build machines\nhosts = {} # destinations\n";
        fs::write(&path, original).unwrap();
        let old = fs::File::open(&path).unwrap();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for name in ["one", "two"] {
                let path = &path;
                let barrier = &barrier;
                scope.spawn(move || {
                    let options = Add {
                        ssh_host: name.into(),
                        name: None,
                        identity_file: None,
                        builder: None,
                    };
                    let machine = Machine {
                        os: "Linux".into(),
                        arch: "x86_64".into(),
                        target: None,
                        cargo: false,
                    };
                    barrier.wait();
                    save(path, &options, name, None, &machine).unwrap();
                });
            }
        });
        let (text, config) = load(&path).unwrap();
        assert_eq!(config.hosts.len(), 2);
        assert_eq!(config.builders.len(), 2);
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
        let options = Add {
            ssh_host: "m4".into(),
            name: None,
            identity_file: None,
            builder: None,
        };
        let machine = Machine {
            os: "Darwin".into(),
            arch: "arm64".into(),
            target: Some("aarch64-apple-darwin".into()),
            cargo: true,
        };
        save(&link, &options, "m4", None, &machine).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(load(&path).unwrap().1.hosts.contains_key("m4"));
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
