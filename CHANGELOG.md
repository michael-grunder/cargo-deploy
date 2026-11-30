# Changelog

All notable changes to this project will be documented here.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- `cargo deploy list` displays configured destinations, builders, Rust targets,
  install directories, and groups without connecting to hosts.
- `cargo deploy add SSH-HOST` registers reachable SSH aliases or `user@host`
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

- Terminal output now includes Unicode status symbols, consistent colors and
  headings, and separate build/host summary lines. Redirected output and dumb
  terminals remain plain; `NO_COLOR` disables color.
