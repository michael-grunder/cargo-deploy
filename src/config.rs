use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::remote::{LOCAL, Location};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub defaults: Defaults,
    #[serde(default)]
    pub builders: BTreeMap<String, Builder>,
    #[serde(default)]
    pub hosts: BTreeMap<String, HostConfig>,
    #[serde(default)]
    pub groups: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct Defaults {
    pub install_dir: PathBuf,
    pub build_dir: PathBuf,
    pub profile: String,
    pub locked: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            install_dir: "~/.local/bin".into(),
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
            .unwrap_or_else(|| vec!["cargo".into(), "build".into()])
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

    pub fn install_dir<'a>(&'a self, defaults: &'a Defaults) -> &'a Path {
        self.install_dir.as_deref().unwrap_or(&defaults.install_dir)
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
        let config: Self = toml::from_str(input).with_context(|| {
            format!("parse configuration {}", path.display())
        })?;
        config.validate().with_context(|| {
            format!("validate configuration {}", path.display())
        })?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<()> {
        validate_path(&self.defaults.install_dir)?;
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
        assert_eq!(config.defaults.install_dir, Path::new("~/.local/bin"));
        assert_eq!(
            config.select(&["a".into()], &["g".into()]).unwrap().len(),
            2
        );
        assert!(config.select(&["unknown".into()], &[]).is_err());
        assert!(config.select(&[], &["unknown".into()]).is_err());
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
