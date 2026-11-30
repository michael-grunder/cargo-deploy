use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::remote::{LOCAL, Location};

/// The build program assumed when a builder configures no `command`.
const CARGO: &str = "cargo";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub local: LocalInstall,
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default)]
    pub builders: BTreeMap<String, Builder>,
    #[serde(default)]
    pub hosts: BTreeMap<String, HostConfig>,
    #[serde(default)]
    pub groups: BTreeMap<String, Vec<String>>,
}

/// Optional Cargo-managed installation on the initiating machine.
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LocalInstall {
    pub enabled: bool,
    pub root: PathBuf,
}

impl Default for LocalInstall {
    fn default() -> Self {
        Self {
            enabled: false,
            root: "~/.cargo".into(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Defaults {
    pub install_dir: Option<PathBuf>,
    pub build_dir: PathBuf,
    pub profile: String,
    pub locked: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            install_dir: None,
            build_dir: "~/.cache/cargo-ssh-deploy".into(),
            profile: "release".into(),
            locked: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Builder {
    pub host: String,
    pub identity_file: Option<PathBuf>,
    pub target: Option<String>,
    pub build_dir: Option<PathBuf>,
    pub command: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct HostConfig {
    pub builder: String,
    pub host: Option<String>,
    pub identity_file: Option<PathBuf>,
    pub install_dir: Option<PathBuf>,
}

impl Builder {
    pub fn location(&self) -> Location {
        Location::new(&self.host, self.identity_file.as_deref())
    }

    pub fn build_dir<'a>(&'a self, defaults: &'a Defaults) -> &'a Path {
        self.build_dir.as_deref().unwrap_or(&defaults.build_dir)
    }

    /// The executable and leading arguments, before deployment arguments.
    pub fn command(&self) -> Vec<String> {
        self.command
            .clone()
            .unwrap_or_else(|| vec![CARGO.into(), "build".into()])
    }

    /// The executable that runs the build; validation rejects an empty
    /// `command`, so a configured one always has a program.
    pub fn program(&self) -> &str {
        self.command
            .as_ref()
            .and_then(|command| command.first())
            .map_or(CARGO, String::as_str)
    }
}

impl HostConfig {
    /// The SSH host, which defaults to the destination's configured name.
    pub fn address<'a>(&'a self, name: &'a str) -> &'a str {
        self.host.as_deref().unwrap_or(name)
    }

    pub fn location(&self, name: &str) -> Location {
        Location::new(self.address(name), self.identity_file.as_deref())
    }

    pub fn install_dir<'a>(
        &'a self,
        defaults: &'a Defaults,
    ) -> Option<&'a Path> {
        self.install_dir
            .as_deref()
            .or(defaults.install_dir.as_deref())
    }
}

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .context("HOME is not set")
}

pub fn default_path() -> Result<PathBuf> {
    let base = match env::var_os("XDG_CONFIG_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => home()?.join(".config"),
    };
    Ok(base.join("cargo-ssh-deploy/config.toml"))
}

pub fn local_path(path: &Path) -> Result<PathBuf> {
    if let Ok(rest) = path.strip_prefix("~") {
        return Ok(home()?.join(rest));
    }
    Ok(path.to_path_buf())
}

pub fn validate_host(host: &str) -> Result<()> {
    let (user, address) = host
        .split_once('@')
        .map_or((None, host), |(user, address)| (Some(user), address));
    let valid_name = |name: &str| {
        !name.is_empty()
            && !name.starts_with('-')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && name.bytes().any(|b| b.is_ascii_alphanumeric())
    };
    let ipv6 = address
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'));
    ensure!(
        user.is_none_or(valid_name)
            && ipv6.map_or_else(
                || valid_name(address),
                |value| value.parse::<std::net::Ipv6Addr>().is_ok()
            ),
        "invalid SSH host {host:?}"
    );
    Ok(())
}

pub fn validate_word(value: &str, kind: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && !value.starts_with('-')
            && !value.chars().any(char::is_control),
        "invalid {kind}: {value:?}"
    );
    Ok(())
}

fn validate_path(path: &Path) -> Result<()> {
    let value = path.to_str().context("configured paths must be UTF-8")?;
    ensure!(
        !value.trim().is_empty() && !value.chars().any(char::is_control),
        "invalid directory {value:?}"
    );
    ensure!(
        !value.starts_with('~') || value == "~" || value.starts_with("~/"),
        "only ~ and ~/ home expansion is supported: {value:?}"
    );
    Ok(())
}

fn validate_identity(identity: Option<&Path>, host: &str) -> Result<()> {
    if let Some(path) = identity {
        validate_path(path).context("invalid identity-file")?;
        ensure!(
            host != LOCAL,
            "identity-file cannot be used with host = local"
        );
    }
    Ok(())
}

impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        let input = fs::read_to_string(path).with_context(|| {
            format!("read configuration {}", path.display())
        })?;
        Self::parse(&input, path)
    }

    /// Parse and validate configuration text; `path` is used only for
    /// error context.
    pub fn parse(input: &str, path: &Path) -> Result<Self> {
        let mut config: Self = toml::from_str(input).with_context(|| {
            format!("parse configuration {}", path.display())
        })?;
        config.expand_local().with_context(|| {
            format!("configure local installation in {}", path.display())
        })?;
        config.validate().with_context(|| {
            format!("validate configuration {}", path.display())
        })?;
        Ok(config)
    }

    /// Resolve the local shortcut into ordinary selectable names, so checks,
    /// listing, groups, and cleanup use the same configuration as deployment.
    /// `validate` checks `local.root` itself, including when disabled.
    fn expand_local(&mut self) -> Result<()> {
        if !self.local.enabled {
            return Ok(());
        }
        ensure!(
            !self.builders.contains_key(LOCAL)
                && !self.hosts.contains_key(LOCAL),
            "[local] enabled reserves the builder and host name 'local'; rename the existing entry or disable [local]"
        );
        self.builders.insert(
            LOCAL.into(),
            Builder {
                host: LOCAL.into(),
                identity_file: None,
                target: None,
                build_dir: None,
                command: None,
            },
        );
        self.hosts.insert(
            LOCAL.into(),
            HostConfig {
                builder: LOCAL.into(),
                host: Some(LOCAL.into()),
                identity_file: None,
                install_dir: Some(self.local.root.join("bin")),
            },
        );
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        validate_path(&self.local.root).context("local: root")?;
        if let Some(path) = &self.defaults.install_dir {
            validate_path(path)?;
        }
        validate_path(&self.defaults.build_dir)?;
        validate_word(&self.defaults.profile, "profile")?;
        for (name, builder) in &self.builders {
            validate_word(name, "builder name")?;
            validate_host(&builder.host)
                .with_context(|| format!("builder {name}"))?;
            validate_identity(builder.identity_file.as_deref(), &builder.host)
                .with_context(|| format!("builder {name}"))?;
            if let Some(path) = &builder.build_dir {
                validate_path(path)
                    .with_context(|| format!("builder {name}: build-dir"))?;
            }
            if let Some(target) = &builder.target {
                validate_word(target, "target")?;
            }
            if let Some(command) = &builder.command {
                ensure!(
                    command.first().is_some_and(|s| !s.trim().is_empty()),
                    "builder {name}: empty build command"
                );
                ensure!(
                    command.iter().all(|s| !s.contains('\0')),
                    "builder {name}: NUL in command"
                );
            }
        }
        for (name, host) in &self.hosts {
            validate_word(name, "host name")?;
            ensure!(
                !self.local.enabled || host.builder != LOCAL || name == LOCAL,
                "host {name}: the implicit local builder is reserved for Cargo installation"
            );
            let address = host.address(name);
            validate_host(address).with_context(|| format!("host {name}"))?;
            validate_identity(host.identity_file.as_deref(), address)
                .with_context(|| format!("host {name}"))?;
            ensure!(
                self.builders.contains_key(&host.builder),
                "host {name}: unknown builder {:?}",
                host.builder
            );
            if let Some(path) = &host.install_dir {
                validate_path(path)
                    .with_context(|| format!("host {name}: install-dir"))?;
            }
        }
        for (group, hosts) in &self.groups {
            validate_word(group, "group name")?;
            for host in hosts {
                ensure!(
                    self.hosts.contains_key(host),
                    "group {group}: unknown host {host:?}"
                );
            }
        }
        Ok(())
    }

    pub fn select(
        &self,
        hosts: &[String],
        groups: &[String],
    ) -> Result<BTreeSet<String>> {
        if hosts.is_empty() && groups.is_empty() {
            return Ok(self.hosts.keys().cloned().collect());
        }
        let mut selected = BTreeSet::new();
        for name in hosts {
            ensure!(self.hosts.contains_key(name), "unknown host {name:?}");
            selected.insert(name.clone());
        }
        for name in groups {
            let Some(members) = self.groups.get(name) else {
                bail!("unknown group {name:?}")
            };
            selected.extend(members.iter().cloned());
        }
        Ok(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn example() -> Config {
        toml::from_str("[builders.b]\nhost='local'\n[hosts.a]\nbuilder='b'\n[hosts.c]\nbuilder='b'\n[groups]\ng=['a','c']").unwrap()
    }

    #[test]
    fn defaults_and_union() {
        let config = example();
        config.validate().unwrap();
        assert!(config.defaults.locked);
        assert_eq!(
            config.defaults.build_dir,
            Path::new("~/.cache/cargo-ssh-deploy")
        );
        assert_eq!(config.defaults.profile, "release");
        assert!(config.defaults.install_dir.is_none());
        assert_eq!(
            config.select(&["a".into()], &["g".into()]).unwrap().len(),
            2
        );
        assert!(config.select(&["unknown".into()], &[]).is_err());
        assert!(config.select(&[], &["unknown".into()]).is_err());
    }

    #[test]
    fn local_install_is_opt_in_and_selectable() {
        let parse = |text| Config::parse(text, Path::new("test.toml"));
        let disabled = parse("").unwrap();
        assert!(!disabled.local.enabled);
        assert!(disabled.select(&[], &[]).unwrap().is_empty());
        let disabled = parse("[local]\nenabled=false").unwrap();
        assert!(disabled.builders.is_empty());
        let config = parse(
            "[local]\nenabled=true\nroot='~/apps'\n[groups]\nhere=['local']",
        )
        .unwrap();
        assert_eq!(config.builders["local"].location(), Location::Local);
        assert_eq!(
            config.hosts["local"].install_dir(&config.defaults),
            Some(Path::new("~/apps/bin"))
        );
        assert_eq!(
            config.select(&[], &[]).unwrap(),
            config.select(&["local".into()], &[]).unwrap()
        );
        assert_eq!(config.select(&[], &["here".into()]).unwrap().len(), 1);
        for text in [
            "[local]\nenabled=true\n[builders.local]\nhost='remote'",
            "[local]\nenabled=true\n[hosts.local]\nbuilder='local'",
            "[local]\nenabled=true\n[hosts.other]\nbuilder='local'",
            "[local]\nenabled=true\nroot=''",
            "[local]\nenabled=true\nroot='~someone/bin'",
            "[local]\nenabled=true\nunknown=true",
        ] {
            assert!(parse(text).is_err(), "accepted {text}");
        }
    }

    #[test]
    fn invalid_config_is_rejected() {
        for text in [
            "unknown=true",
            "[defaults]\nlockd=true",
            "[builders.b]\nhost='local'\nunknown=1",
            "[hosts.a]\nbuilder='b'\nunknown=1",
        ] {
            assert!(toml::from_str::<Config>(text).is_err());
        }
        let mut config = example();
        config.hosts.get_mut("a").unwrap().builder = "missing".into();
        assert!(config.validate().is_err());
        let mut config = example();
        config.builders.get_mut("b").unwrap().command = Some(vec![]);
        assert!(config.validate().is_err());
        for host in [
            "",
            "-oProxyCommand=evil",
            "foo bar",
            "foo;touch /tmp/x",
            "a\nb",
            "@",
            "user@-option",
            "a@b@c",
            "alias:22",
            "[not-ipv6]",
        ] {
            assert!(validate_host(host).is_err());
        }
        for host in ["m4", "user@host", "127.0.0.1", "[::1]"] {
            validate_host(host).unwrap();
        }
        assert!(validate_path(Path::new("")).is_err());
        assert!(validate_path(Path::new("~someone/bin")).is_err());
        assert_eq!(
            local_path(Path::new("~/bin")).unwrap(),
            home().unwrap().join("bin")
        );
    }
}
