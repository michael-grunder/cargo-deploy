# Changelog

All notable changes to this project will be documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Fixed

- A local failure before source synchronization starts, such as a source
  filename containing a newline, no longer leaves a stale remote workspace
  lock that blocks later deployments.
- Invalid `build-dir` and `install-dir` values now name the builder or host
  they belong to.
- Source synchronization and environment checks support macOS's bundled
  rsync 2.6.9 and openrsync without requiring `--protect-args`, while keeping
  remote paths safely quoted and deletion confined to the source directory.
- Avoid openrsync transfer stalls with `--delete-excluded`; sender-only
  source filters preserve removal of deleted and newly excluded files.

### Added

- `cargo ssh-deploy list` displays configured destinations, builders, Rust targets,
  install directories, and groups without connecting to hosts.
- `cargo ssh-deploy add SSH-HOST` registers reachable SSH aliases or `user@host`
  destinations, detects OS/architecture and available Rust host triples, and
  preserves existing configuration comments and settings.
- Optional explicit identity files for registration, builders, and destinations,
  used consistently by SSH, rsync, SCP, and environment checks.
- Global configuration for independent builders, destinations, and host groups.
- Cargo package and binary discovery, feature/profile selection, deployment
  planning, dry runs, configuration listings, and environment checks.
- Concurrent local and SSH builds, current-workspace synchronization, persistent
  build caches, and workspace locking across deployment invocations.
- Cargo JSON artifact discovery and coordinator-based artifact distribution.
- Atomic executable replacement with isolated destination failures, retained
  build diagnostics, and a final deployment summary.
- Example configuration, workflow documentation, and mock-based integration tests.

### Changed

- Renamed the crate and executable to `cargo-ssh-deploy`, invoked with
  `cargo ssh-deploy`. Default configuration and remote cache directories
  now use `cargo-ssh-deploy`; existing configs can be moved or selected with
  `--config`, and an explicit `build-dir` can reuse existing caches.
  The GitHub repository remains `michael-grunder/cargo-deploy`.
- Interactive TTY deployments now render Cargo-style live-updating progress
  with one colored line per deploy target across transfer, build, retrieval,
  and installation phases, including live `cargo build` crate progress bars
  and counts. Non-TTY output, `TERM=dumb`, and `--verbose` remain
  line-oriented; `NO_COLOR` disables color.
- Terminal output now includes Unicode status symbols, consistent colors and
  headings, and separate build/host summary lines. Redirected output and dumb
  terminals remain plain; `NO_COLOR` disables color.
