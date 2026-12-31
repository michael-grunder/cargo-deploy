# Changelog

All notable changes to this project will be documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Opt-in `[local]` configuration to run `cargo install --path` on the
  initiating machine alongside remote builds, with Cargo installation
  tracking, a configurable root, and `local` host/group selection.
- `cargo deploy add-local [--root PATH]` to enable local Cargo installation
  with platform/toolchain detection and defaults, preserving existing
  settings.
- Batch registration with `cargo deploy add HOST...`, sharing builder and
  identity overrides across hosts and skipping repeated names.
- `cargo deploy add --force` to re-probe and replace existing destinations
  and their native builders, or just destinations when using `--builder`.
- `cargo deploy clean` to remove the current workspace's local and remote
  build artifacts with deployment locking, host/group selection, and a
  dry run that previews cache paths. Installed binaries are preserved.
- `cargo deploy completions bash|zsh` generates startup scripts for
  context-aware command, flag, path, destination, group, and builder
  completion. Host registration uses the shell's SSH host completion;
  configured names refresh without regenerating the script.

### Changed

- When `install-dir` is omitted, prefer an existing `~/.cargo/bin` on each
  destination, falling back to `~/.local/bin`. Explicit host and global
  paths still take precedence; listing and dry runs show automatic
  selection.
- `--check` reports every selected destination and builder on its own line
  and keeps checking after a failure on the initiating machine, so one
  failing check no longer hides the rest. Local install directories are
  reported like remote prerequisites, and the exit status is unchanged.
- Host registration warns and skips existing destination names without
  connecting, continuing to add the remaining hosts in a batch.
- Host registration reports SSH connection failures as nonfatal skips and
  continues with the remaining hosts, even when no host is reachable.
- Listing without a configuration file or configured targets now succeeds
  with a yellow notice and a hint to add one or more hosts using
  `cargo deploy add`. Malformed and unreadable files still report errors.

### Fixed

- Sync the workspace's `Cargo.lock` even when ignored and untracked so
  remote `--locked` builds use the same dependencies as local builds.
- Release remote workspace locks automatically when their owning processes
  exit, allowing deployments from different initiating machines without
  abandoned mkdir locks. Surviving remote operations remain protected and
  delayed commands from old sessions are rejected. Remote builders now need
  core Perl; artifact retrieval uses SSH under the operation lock.
- Isolate the new lock protocol in `v2-` build caches so older installed
  versions cannot bypass it. Existing caches and legacy locks are preserved;
  the first deployment with the new version rebuilds its cache.
- Find Homebrew-installed rustup in noninteractive SSH sessions when
  registering hosts, checking prerequisites, and building, without
  overriding toolchains already on the remote PATH.

## [0.1.1] - 2026-11-29

### Fixed

- Install the `cargo-deploy` executable so the command is `cargo deploy`,
  while keeping the crates.io package name `cargo-ssh-deploy`. This replaces
  the v0.1.0 `cargo ssh-deploy` command; configuration and cache paths are
  unchanged.

## [0.1.0] - 2026-11-29

### Added

- Initial crates.io release of `cargo-ssh-deploy` (`cargo ssh-deploy`) for
  building Rust binaries once per configured builder and atomically deploying
  them across Linux and macOS machines over SSH.
- Global TOML configuration (`$XDG_CONFIG_HOME/cargo-ssh-deploy/config.toml`)
  for independent builders, destinations, host groups, defaults, and optional
  local SSH identity files used consistently across SSH, rsync, SCP, and checks.
- `cargo ssh-deploy add SSH-HOST` to register reachable SSH aliases or
  `user@host` destinations, detect remote OS/architecture and available Rust
  host triples, and update configuration atomically while preserving comments
  and existing settings.
- `cargo ssh-deploy list`, `--list-hosts`, and `--list-builders` to inspect
  configured destinations, builders, Rust targets, install directories, and
  groups without connecting to hosts.
- Cargo workspace package and binary discovery, feature/profile/lockfile
  selection, deployment planning, `--dry-run`, and concurrent `--check`
  environment verification.
- Concurrent local and SSH builds with current-workspace source synchronization
  (supporting rsync 3+, Apple's bundled rsync 2.6.9, and openrsync), persistent
  per-builder remote caches, and workspace locking across concurrent
  invocations.
- Cargo JSON artifact discovery, coordinator-based SFTP retrieval, and atomic
  per-binary executable replacement with isolated build and destination
  failures.
- Cargo-style live TTY deployment progress showing per-destination phases and
  live `cargo build` crate progress, plain line-oriented output for non-TTY,
  `TERM=dumb`, `NO_COLOR`, and `--verbose`, retained build diagnostics, and
  separate build and host summaries.
- Example configuration (`config.example.toml`), workflow documentation, and
  mock-based integration tests.

[Unreleased]: https://github.com/michael-grunder/cargo-deploy/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/michael-grunder/cargo-deploy/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/michael-grunder/cargo-deploy/releases/tag/v0.1.0
