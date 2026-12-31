# cargo-ssh-deploy

Build Rust binaries once per configured builder and install them across a
private network over SSH.

`cargo deploy` synchronizes your current workspace, including uncommitted
changes, builds on independent builders concurrently, and atomically
replaces the executables on every destination. It needs no remote agent,
Git push, per-project deployment file, or privileged installation.

## Contents

- [Installation](#installation)
- [Prerequisites](#prerequisites)
- [Quick start](#quick-start)
- [Configuration](#configuration)
- [Registering hosts](#registering-hosts)
- [Usage](#usage)
- [Shell completions](#shell-completions)
- [Local and cross-compilation workflows](#local-and-cross-compilation-workflows)
- [How deployment works](#how-deployment-works)
- [Troubleshooting](#troubleshooting)
- [Known limitations](#known-limitations)
- [Development](#development)
- [License](#license)

## Installation

Install from [crates.io](https://crates.io/crates/cargo-ssh-deploy):

```sh
cargo install cargo-ssh-deploy
```

Or from a local checkout:

```sh
cargo install --path .
```

Use current stable Rust (edition 2024). Linux and macOS are supported.

The package is named `cargo-ssh-deploy` and installs the `cargo-deploy`
binary, invoked as `cargo deploy` or directly as `cargo-deploy`. The
repository is
[`michael-grunder/cargo-deploy`](https://github.com/michael-grunder/cargo-deploy).

### Upgrading

Nothing is migrated automatically, and old files are never moved or deleted.

- **From v0.1.0:** the command is now `cargo deploy` rather than
  `cargo ssh-deploy`. The configuration location is unchanged.
- **From an earlier `cargo-deploy` source build:** move your configuration
  to `cargo-ssh-deploy/config.toml` or pass its old path with
  `--config PATH`. The default remote cache is now
  `~/.cache/cargo-ssh-deploy`; set `build-dir = "~/.cache/cargo-deploy"` to
  keep using existing caches.
- **From any version before the `v2-` cache layout:** builder caches now
  use OS file locks instead of lock directories, so the first deployment
  rebuilds in a new cache directory. See
  [Remote build directories](#remote-build-directories).

Install the updated executable on every machine you initiate deployments
from. Older executables keep using the old caches and locks.

## Prerequisites

**Initiating machine** (where you run `cargo deploy`):

- Cargo, for project discovery.
- For remote builders or destinations: OpenSSH `ssh`. Remote builds also
  need rsync. Artifact retrieval uses SSH directly.

**Remote builders:**

- A working Rust toolchain with the selected targets, linkers, and system
  libraries.
- rsync, available in the noninteractive SSH environment. rsync 3+, Apple's
  bundled rsync 2.6.9, and openrsync are supported.
- Perl with its core `Fcntl` module, for OS-managed workspace locks. No Perl
  packages, remote daemon, or installed cargo-deploy are needed.

**Destinations:** SSH plus `sh` and the standard utilities it calls:
`cat`, `mkdir`, `mktemp`, `wc`, `tr`, `test`, `chmod`, `mv`, `rm`, and
`dirname` for `--check`.

Local-only deployments need neither SSH nor rsync.

Only the initiating machine authenticates to other machines, using your
existing SSH aliases, agents, identity files, ProxyJump, and multiplexing
settings. SSH runs in batch mode: host keys must already be trusted, no
passwords are prompted for, and host-key verification stays enabled.

## Quick start

```sh
# Register machines by their existing SSH aliases.
cargo deploy add hydra cthulhu m4
cargo deploy add-local

# Verify connectivity and build prerequisites.
cargo deploy --check

# From a Rust project: preview, then deploy.
cargo deploy --dry-run
cargo deploy
```

## Configuration

### Location

The global configuration file is
`$XDG_CONFIG_HOME/cargo-ssh-deploy/config.toml`, or
`~/.config/cargo-ssh-deploy/config.toml` when `XDG_CONFIG_HOME` is unset or
empty. The same location is used on Linux and macOS. Override it with
`--config PATH`.

`add` and `add-local` create the file. Listing targets or builders treats a
missing file as empty; other commands require it. Malformed or unreadable
configuration is always an error. There is no per-project deployment
configuration.

### Example

This configuration runs **three builds and five installations** (add
`[local]` to install on the initiating machine too). A commented version
with optional keys is in
[config.example.toml](https://github.com/michael-grunder/cargo-deploy/blob/main/config.example.toml):

```toml
[defaults]
# Omit to prefer existing ~/.cargo/bin, falling back to ~/.local/bin.
# install-dir = "~/.cargo/bin"
build-dir = "~/.cache/cargo-ssh-deploy"
profile = "release"
locked = true

[builders.linux-x86]
host = "hydra"
target = "x86_64-unknown-linux-gnu"

[builders.linux-arm]
host = "pi"
target = "aarch64-unknown-linux-gnu"

[builders.macos-arm]
host = "m4"
target = "aarch64-apple-darwin"

[hosts.hydra]
builder = "linux-x86"

[hosts.cthulhu]
builder = "linux-x86"

[hosts.pi]
builder = "linux-arm"

[hosts.m4]
builder = "macos-arm"

[hosts.m1]
builder = "macos-arm"

[groups]
linux = ["hydra", "cthulhu", "pi"]
macos = ["m4", "m1"]
desktop = ["hydra", "cthulhu", "m4", "m1"]
```

### Builders and destinations

A **builder** is an independent build configuration: a machine, a target,
and a command. Each builder runs at most one build per deployment, shared
by every destination assigned to it. Two builders with the same target are
still separate builds.

A **destination** (a `[hosts.NAME]` entry) is a machine that receives the
binaries. Each destination names exactly one builder.

Assign destinations based on actual binary compatibility. Matching
architectures or target triples alone do not ensure compatible libc, shared
libraries, OS versions, or CPU features, so cargo-ssh-deploy never infers
compatibility.

### Reference

`[local]` (optional; see
[Local and cross-compilation workflows](#local-and-cross-compilation-workflows)):

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `false` | Also build and install the selected package locally with Cargo. |
| `root` | `"~/.cargo"` | Cargo installation root; executables go in its `bin/` directory. |

`[defaults]` (optional):

| Key | Default | Meaning |
| --- | --- | --- |
| `install-dir` | automatic | Install directory on every destination. |
| `build-dir` | `"~/.cache/cargo-ssh-deploy"` | Persistent cache directory on remote builders. |
| `profile` | `"release"` | Cargo build profile. |
| `locked` | `true` | Pass `--locked` to Cargo. |

`[builders.NAME]`:

| Key | Required | Meaning |
| --- | --- | --- |
| `host` | yes | SSH host, or `"local"` to build on the initiating machine. |
| `target` | no | Rust target triple; omitted means the builder's native target. |
| `build-dir` | no | Overrides `defaults.build-dir`. |
| `command` | no | Executable and arguments; defaults to `["cargo", "build"]`. Not evaluated by a shell. |
| `identity-file` | no | Local SSH identity file. |

`[hosts.NAME]`:

| Key | Required | Meaning |
| --- | --- | --- |
| `builder` | yes | Name of the builder that produces this destination's binaries. |
| `host` | no | SSH host, or `"local"`; defaults to `NAME`. |
| `install-dir` | no | Overrides `defaults.install-dir`. |
| `identity-file` | no | Local SSH identity file. |

`[groups]` maps a group name to a list of destination names (not SSH
aliases). Groups cannot contain other groups.

### Install directories

With no `install-dir` at either level, each destination uses `~/.cargo/bin`
if that is a directory, and otherwise `~/.local/bin`, creating it if needed.

- An explicit host or global `install-dir` always wins, even if the
  directory does not exist yet.
- The choice is made per destination, on that destination, and the selected
  path is reported during deployment. `list` and dry runs show
  `auto (...)` instead, because they never contact hosts.
- Automatic selection uses `~/.cargo/bin` literally; a custom Cargo root
  needs an explicit `install-dir`.
- An installation failure in the chosen directory is reported as a failure;
  no other directory is tried.
- The opt-in `[local]` Cargo installation ignores `install-dir` entirely
  and uses `local.root`.

### Paths and identity files

- A leading `~` or `~/` expands against the home directory of the machine
  the path belongs to: remote paths expand on the remote machine. `~user` is
  unsupported, and environment variables are not substituted.
- Relative remote directories are relative to the SSH session's initial
  directory. Relative local install directories are relative to the
  directory where cargo-ssh-deploy was invoked.
- `identity-file` always names a file on the initiating machine and is
  passed to every SSH and rsync connection for that machine. `~/` expands
  locally and relative paths resolve against the invoking directory, so
  prefer absolute paths or `~/`. Without it, SSH selects identities from its
  configuration and agent. It cannot be used with `host = "local"`.

### Validation

The whole configuration is validated before any remote operation. Unknown
fields, unknown builder or destination references, empty commands or
directories, and unsafe SSH host names are rejected.

SSH hosts may be aliases, DNS names, IPv4 addresses, or bracketed IPv6
addresses, optionally prefixed with `user@`. Put ports and other connection
options in your SSH configuration.

## Registering hosts

`cargo deploy add` registers one or more machines using existing SSH aliases
or `user@host` addresses:

```sh
cargo deploy add mini cthulhu hydra
cargo deploy add mike@192.168.1.50 --name arm-server \
  --identity-file ~/.ssh/deploy_ed25519
cargo deploy add linux2 linux3 --builder hydra
cargo deploy add pi5 --force
```

| Option | Meaning |
| --- | --- |
| `SSH-HOST...` | One or more SSH aliases or `user@host` addresses; required. |
| `--name NAME` | Destination and new-builder name; single-host additions only. |
| `-i, --identity-file PATH` | Local identity file to pass to SSH and rsync. |
| `--builder NAME` | Assign an existing builder instead of creating one. |
| `--force` | Re-probe and replace existing destination and native-builder entries. |
| `--config PATH`, `-v, --verbose` | Shared options, accepted before or after `add`. |

### What `add` does

For each host it checks SSH connectivity, detects the remote OS and
architecture, and writes a destination with its own native builder. The
builder's `target` comes from `rustc -vV` when available;
cargo-ssh-deploy never guesses a Linux ABI from `uname`. Without a detected
triple, `target` is omitted and Cargo uses its native default.

The SSH host is saved as given, so SSH keeps resolving its hostname, user,
port, identity, and proxy settings, including `Include` and `Match` rules.
`add` never edits `~/.ssh/config`, copies private keys, or installs
software. An explicit `--identity-file` is saved as an absolute local path.

If Rust or Cargo is missing, registration still succeeds and prints a
prerequisite warning. Run `cargo deploy --check` afterwards to verify
readiness.

Registration works outside a Rust project, creates the configuration
directory if needed, preserves comments and existing settings, replaces the
file atomically, and serializes concurrent additions with a persistent
`config.toml.lock` sidecar. A symlinked configuration keeps its symlink and
the target file's permissions.

### Batches and conflicts

All hosts in one invocation share the same options. `--name` is only allowed
with one host; otherwise each destination and native builder is named after
its SSH host.

- A repeated host in the same invocation is reported as skipped and
  contacted once.
- An existing destination name produces a warning and is skipped without an
  SSH connection or configuration change. Matching uses the configuration
  name (`--name`, or the SSH host).
- An unknown or unreachable host, or an authentication failure, is reported
  as `SKIP` with the SSH diagnostic. Nothing is written for it.
- Registration continues with the remaining hosts and succeeds even when
  every host is skipped, so the same host list can be reused on machines
  where some aliases (including the machine itself) are unavailable.
- Each successful addition is saved immediately; a later failure does not
  undo earlier ones.
- Invalid arguments, name conflicts, and malformed configuration are
  rejected before contacting any host. Unsupported platforms, invalid probe
  responses, missing local tools, and write errors remain fatal.

Only the literal `local` bypasses SSH; use
[`add-local`](#local-and-cross-compilation-workflows) for this machine.

### Replacing entries

A builder-name collision is an error unless you pass `--force`, select an
existing `--builder`, or choose another `--name`.

`--force` replaces entries after a successful probe:

- Without `--builder`, both the destination and its same-named builder are
  replaced with newly detected settings, dropping their previous overrides.
  Other destinations using that builder get its new settings too.
- With `--builder NAME`, only the destination is replaced; builders are
  preserved.
- Groups and unrelated entries are preserved, and a failed probe leaves
  existing entries untouched.

`--builder` is an explicit compatibility decision; matching architectures
never group builders automatically.

## Usage

Run from within a package, or pass a manifest:

```sh
cargo deploy
cargo deploy --host hydra --host m4
cargo deploy --group linux --host m1
cargo deploy -p my-app --bin my-app --features "tls,cli"
cargo deploy --manifest-path ../my-app/Cargo.toml --profile dev --unlocked
cargo deploy --dry-run
cargo deploy --check
cargo deploy list
cargo deploy clean --dry-run
cargo deploy clean --host m4
cargo deploy --list-hosts --list-builders
cargo deploy --verbose
cargo deploy completions zsh
cargo-deploy --help
```

| Option | Meaning |
| --- | --- |
| `--host NAME` | Select a configured destination; repeatable. |
| `--group NAME` | Select a group; repeatable, unioned with hosts. |
| `-p, --package SPEC` | Workspace package name, `name@version`, `name:version`, or exact metadata package ID. |
| `--bin NAME` | Select a binary; repeatable. |
| `--features FEATURES` | Space/comma-separated Cargo features; repeatable. |
| `--all-features` | Enable all package features. |
| `--no-default-features` | Disable default features. |
| `--profile PROFILE` | Override the configured build profile. |
| `--locked` / `--unlocked` | Override the lockfile policy; mutually exclusive. |
| `--manifest-path PATH` | Choose the Cargo manifest. |
| `--config PATH` | Choose the global deployment configuration. |
| `--dry-run` | Print the plan without building or connecting to hosts. |
| `--check` | Check selected machines and prerequisites. |
| `--list-hosts` / `--list-builders` | Print configured destinations or builders. |
| `-v, --verbose` | Show external commands and stream compiler diagnostics. |
| `-h, --help` / `-V, --version` | Show help or version. |

The subcommands are `add`, `add-local`, `list`, `clean`, and `completions`.
Each takes its own options plus the shared `--config` and `--verbose`; a
deployment option used beside a subcommand is an error rather than being
silently ignored.

### Selecting destinations, packages, and binaries

With no `--host` or `--group`, every configured destination is selected.
Host and group selections are unioned and deduplicated.

One package is deployed at a time. The current package (or the package of
`--manifest-path`) is selected; in a virtual workspace, a single default
member is selected. An ambiguous virtual workspace requires `--package`.

All of the package's eligible binaries are built by default. Binaries whose
`required-features` are not enabled are omitted; selecting one explicitly
with `--bin` reports the missing features. Artifact locations come from
Cargo's JSON messages, so custom profiles and target layouts work.
Dependency executables, examples, tests, and build scripts are never
installed. Local Cargo invocations honor the `CARGO` environment variable.

### Inspecting without deploying

`cargo deploy list` prints a table of destinations with their SSH hosts,
builders, Rust targets (`native` when none is configured), and effective
install directories, followed by groups. `--list-hosts` and
`--list-builders` print the same configuration as plain lines. Listing works
outside a Rust project and never contacts hosts or invokes Cargo. With no
configuration file or no configured targets, it succeeds with a notice and a
hint to add a host.

`--dry-run` prints the package, binaries, builders, build commands, sync
paths, caches, and install paths. It inspects the project with
`cargo metadata --no-deps` and `cargo locate-project` only: it does not
resolve or download dependencies, change `Cargo.lock`, connect to hosts,
build, synchronize, or create directories. It still validates the workspace
layout and source eligibility.

`--check` verifies connectivity, required tools, configured Rust targets,
and directory access, using one SSH session per machine with bounded
parallelism. It works outside a Rust project and never installs software or
Rust targets. A local destination check briefly creates and removes a probe
file in the nearest existing ancestor of its install directory. Each
selected machine is reported on its own line, local destinations and
builders included, and checking continues after a failure so that one
machine does not hide the others. The exit status is nonzero if any check
failed.

### Output and exit status

When `stdout` is a capable terminal (and `--verbose` is not set), deployment
renders one live-updating line per destination in Cargo's style. Each line
shows a right-aligned colored phase verb (`Connecting`, `Syncing`,
`Building`, `Retrieving`, `Installing`, `Deployed`, `Skipped`, `Failed`),
elapsed time, and live Cargo compile progress
(`[===>   ] done/total: crates`) parsed from `cargo build` as packages
compile.

`NO_COLOR` disables colors while keeping terminal symbols and live updates.
When `stdout` is redirected, `TERM=dumb`, or `--verbose` is set, output uses
one line per event labeled with builder and destination names; redirected
output and `TERM=dumb` stay plain ASCII without escape sequences.

Build failure diagnostics are retained and printed cleanly after live
progress finishes; `--verbose` also streams commands and diagnostics as they
arrive. A failed build skips only its own destinations, and a failed
installation affects only its destination.

The final summary reports elapsed time, successful and failed builds, and
successful, failed, and skipped destinations. The exit status is nonzero if
anything failed.

## Shell completions

Generate and source completions for Bash or Zsh. Both `cargo deploy` and
`cargo-deploy` are supported, including `cargo +toolchain deploy`. Keep
`cargo-deploy` on your `PATH`; the script queries it when you press Tab.

For **Bash**, add this after your bash-completion and Cargo completion setup
in `~/.bashrc` (or the startup file your login shell sources):

```bash
source <(cargo deploy completions bash)
```

Load the `bash-completion` package for SSH aliases and complete handling of
paths and `--option=value`. Basic command and option completion also works
without it. macOS's Bash 3.2 is supported with a compatible bash-completion
version.

For **Zsh**, add this to `~/.zshrc`, after your completion framework or
`compinit` and any Cargo completion setup:

```zsh
# Omit these two lines if your shell setup already runs compinit.
autoload -Uz compinit
compinit
source <(cargo deploy completions zsh)
```

The scripts preserve an existing Cargo completion function for other Cargo
commands and define `_cargo-deploy` for subcommand delegation. Source them
last if another completion setup replaces the `cargo` handler. With no
existing Cargo handler, they complete `deploy` at the Cargo command level.

Completion covers:

- Subcommands and their applicable flags, plus `bash`/`zsh` shell names.
- Configured destinations for `--host`, groups for `--group`, and builders
  for `add --builder`, including the opt-in `local` destination and builder.
- SSH hosts for `add`, using the shell's SSH completion helper and its
  configuration, including `user@host` prefixes.
- Local paths for configuration, manifests, identity files, and install
  roots.

Configured names refresh on each Tab press and respect `--config PATH` or
`--config=PATH` before the cursor. Completion never builds, deploys, or
connects to an SSH host. Missing or malformed configuration produces no
configured-name suggestions; flags still complete, and normal commands still
report configuration errors. Package, binary, feature, and profile values
are entered manually.

To save a script instead of generating it at every startup:

```sh
cargo deploy completions zsh > ~/.cargo-deploy.zsh
# Add: source ~/.cargo-deploy.zsh to ~/.zshrc after completion setup.
```

Regenerate saved scripts after upgrading cargo-ssh-deploy. To try a local
build before installing it, put `target/debug` on `PATH` and source
`./target/debug/cargo-deploy completions bash` or `zsh` through process
substitution as above.

## Local and cross-compilation workflows

### Installing on the initiating machine

To install the current project on the machine you run `cargo deploy` from,
as part of the same deployment:

```sh
cargo deploy add-local
# Optional override; executables go in ~/apps/bin.
cargo deploy add-local --root ~/apps
```

`add-local` works outside a Rust project, detects the local OS,
architecture, and Rust host triple, and checks Cargo using `CARGO` when set.
It enables the `[local]` stanza without pinning a target, so local
installations keep using the machine's native toolchain. Missing Rust or
Cargo only warns. No software is installed during setup.

The install root defaults to `~/.cargo`. An existing root is preserved
unless `--root` is given, and Cargo's own environment and configuration
install-root settings do not change this default. Rerunning the command is
safe and re-enables a disabled stanza. Existing explicit builders or hosts
named `local` must be renamed first. Updates preserve other settings and use
the same locking and atomic replacement as `add`. `--config` and
`--verbose` work before or after `add-local`.

You can also write the stanza yourself:

```toml
[local]
enabled = true
# root = "~/.cargo"  # Executables go in ~/.cargo/bin.
```

Enabling it creates a destination and builder named `local`. Those names
must not already exist in `[hosts]` or `[builders]`, and other destinations
cannot use this implicit builder. Groups can include `local`.

The job runs `cargo install --path <selected-package-directory>`
concurrently with the remote builders:

- Cargo performs both the build and the installation, so the package
  appears in `cargo install --list`. Replacement and tracking are Cargo's;
  `--force` is not added.
- `root` is passed as `--root` and takes precedence over Cargo's
  environment and configuration install-root settings. Relative roots
  resolve against the invocation directory. `defaults.install-dir` does not
  apply.
- Package, binary, feature, profile, and lockfile selections apply here too.
  The job honors `CARGO`, uses the workspace's existing target cache, and
  holds the same deployment lock as other local builders and cleanup.
- Because one command builds and installs, a failure is reported as a failed
  build with the local destination skipped.
- A local failure does not cancel remote jobs and vice versa; the final
  status is unsuccessful if either fails.

With no selectors, `cargo deploy` includes `local`. Use `--host local` for
only the local installation, or include `local` in a group; any other
explicit selection excludes it. Disabling or omitting `[local]` preserves
existing behavior, and a configuration containing only
`[local] enabled = true` works.

`--dry-run` previews the exact command and install paths; `list`,
`--list-hosts`, `--list-builders`, `--check`, and `clean --host local` also
recognize this destination. Cleanup removes its build cache while preserving
installed binaries and Cargo's installation records.

### Building locally for remote destinations

`host = "local"` bypasses SSH. A local builder builds in the workspace using
its existing Cargo target directory; a local destination installs on the
initiating machine. Only the literal value `local` is treated this way;
hostnames such as `localhost` use SSH.

```toml
[builders.native]
host = "local"
# No target: use the local toolchain's native target.

[hosts.here]
host = "local"
builder = "native"
# Omit to prefer existing ~/.cargo/bin, falling back to ~/.local/bin.
# install-dir = "~/.cargo/bin"
```

### Cross-compiling

Configure an already provisioned builder:

```toml
[builders.arm-cross]
host = "hydra"
target = "aarch64-unknown-linux-gnu"
command = ["cargo", "zigbuild"]
build-dir = "~/build caches/cargo-ssh-deploy"

[hosts.pi]
builder = "arm-cross"
```

cargo-ssh-deploy appends the package, binary, profile, feature, lockfile,
target, and JSON message-format arguments to any `command`. A custom command
must accept those arguments and emit Cargo compiler-artifact messages.
Toolchains, linkers, SDKs, and cross-compilation tools are your
responsibility.

## How deployment works

### Remote build directories

Each remote builder keeps a persistent directory beneath `build-dir`:

```text
v2-project-<workspace-hash>-project-<builder-name-hash>/
    source/              synchronized workspace
    target/              persistent CARGO_TARGET_DIR
    .deploy-reservation  OS lock spanning the deployment job
    .deploy-operation    OS lock retained by each remote operation
    .deploy-owner        unique session token; rejects delayed old commands
```

The hashes cover the canonical local workspace path and the builder name, so
independent builders on one machine never share a cache. Moving a workspace
or renaming a builder starts a new cache. Repeated deployments reuse Cargo's
incremental artifacts, its registry caches, and rsync's incremental
transfers.

You can initiate deployments from any configured machine. Checkouts with
identical absolute workspace paths and builder names share the builder's
cache; different paths or builder names use separate caches. An active job
protects its cache from synchronization or cleanup by any other initiator: a
conflicting deployment reports `workspace locked`, and you can retry once
the active job finishes. Switching initiators after completion needs no lock
cleanup. The initiating checkout supplies the sources, including uncommitted
changes; deployment does not update the other machines' development
checkouts.

The `v2-` prefix separates these OS-managed locks from the mkdir locks used
by earlier versions. The first deployment with this version rebuilds in the
new cache; old caches and stale lock directories are left untouched and are
not used. `clean` operates on the current layout only.

### Source synchronization

Source selection honors `.gitignore`, `.ignore`, and Git's ignore settings.
Files tracked by Git and the workspace root's `Cargo.lock` are included
even if ignored. Untracked, unignored files are included too. Git is
optional.

The following are always excluded, even if tracked:

- `.git`, Cargo `target` directories, and the target directory reported by
  Cargo. Source modules named `target` (such as `src/target/`) are kept.
- `.cargo-ssh-deploy-*` and legacy `.cargo-deploy-*` temporary paths.
- `.env*`, `.ssh`, `.aws`, `.gnupg`, `credentials`, `credentials.toml`,
  `id_rsa`, `id_ed25519`, `*.pem`, and `*.key`.

These are conservative filename rules, not a secret detector: keep secrets
outside the workspace. A manifest or declared target source excluded by
these rules is an error. Other build-script inputs cannot be inferred, so
make sure they are eligible source files.

Synchronization uses rsync with deletion, confined to `source/`. The sibling
`target/` cache is preserved during deployment. Only symlinks to included
files inside the workspace are synchronized; directory symlinks and links
outside it are rejected. Local path dependencies outside the workspace,
including transitive ones and workspace patches, are rejected before any
remote work.

Synchronization is not a filesystem snapshot: avoid editing sources during a
deployment.

### Locking

Remote jobs hold an OS file lock through synchronization, compilation, and
artifact retrieval. Each operation also takes its own lock and verifies the
job's unique session token. This protects against both orphaned work after a
connection loss and delayed commands from an earlier deployment.

If the coordinator exits or its SSH session closes, its reservation is
released automatically. Any surviving synchronization, build, retrieval, or
cleanup process retains an operation lock until it exits, and a new
deployment cannot take over while that work is active. No timestamp,
timeout, or PID check is used to guess whether a lock is stale, so a broken
connection that has not been detected yet can still hold a live reservation.

Lock files remain on disk; their existence does not mean the cache is
locked. Never delete `.deploy-reservation` or `.deploy-operation` to unlock
an active cache: replacing the inode would defeat OS locking. Keep build
caches on a filesystem with working `flock` semantics (ordinary local Linux
and macOS filesystems qualify).

Local builds sharing a target directory hold an OS file lock until their
artifacts are snapshotted.

### Installation

Remote artifacts are streamed over SSH to a local temporary directory while
holding an operation lock. Each destination then receives the bytes over SSH
into a unique temporary file in its install directory. The byte count is
verified and permissions are set before an atomic rename, so a failed
transfer keeps the previous executable and running processes keep their old
file. Local installation also stages in the destination directory.

Atomicity is per binary: when a package has several binaries, a destination
can end up with some updated if a later one fails. Ordinary builder and host
deployments do not touch Cargo's installation bookkeeping; the opt-in
`[local]` job delegates installation and bookkeeping to `cargo install`.

### Cleaning build artifacts

Build caches persist until explicitly cleaned; there is no size limit or
age-based eviction. Run cleanup from the workspace, or supply its manifest:

```sh
cargo deploy clean --dry-run
cargo deploy clean
cargo deploy clean --host m4
cargo deploy clean --group linux
cargo deploy clean --manifest-path ../my-app/Cargo.toml
```

With no selectors, cleanup covers the builders used by all configured
destinations. `--host` and `--group` select destinations' builders, and a
shared builder is cleaned once. Put these options after `clean`; `--config`
and `--verbose` are also accepted. `--dry-run` prints paths without deleting
files or connecting to hosts, and does not measure sizes.

Cleanup removes the entire selected workspace target cache, including all
packages, profiles, and compilation targets. It preserves synchronized
sources, installed executables, and Cargo's registry and Git caches. Local
builders share the target directory reported by Cargo (including a custom
`CARGO_TARGET_DIR`), so cleaning it also removes artifacts from your
ordinary local builds; the target directory itself and the deployment lock
file remain. Remote `source/` and workspace directories remain too.

Cleanup uses the deployment locks: local cleanup waits for other local
deployments, while a locked remote builder reports an error. A failure does
not prevent cleanup of the other selected builders, but the command exits
unsuccessfully if any cleanup fails. An interrupted remote cleanup keeps its
operation lock until the deletion process exits. Avoid running ordinary
`cargo build` or `cargo clean` concurrently with this command; those
commands do not honor the deployment lock.

The next deployment rebuilds the removed artifacts. Cleanup covers only the
current workspace path and configured builders; caches left by moved
workspaces or renamed and removed builders need manual cleanup.

## Troubleshooting

- **Authentication or unknown host key:** establish trusted SSH access with
  your SSH configuration first, then run `cargo deploy --check`. Batch mode
  cannot prompt for passwords or new host keys.
- **Cargo or rsync not found over SSH:** remote commands prepend
  `${CARGO_HOME:-$HOME/.cargo}/bin`, `~/.local/bin`, `/opt/homebrew/bin`,
  and `/usr/local/bin` to `PATH`, then append Homebrew's rustup locations
  (`/opt/homebrew/opt/rustup/bin` and `/usr/local/opt/rustup/bin`) as
  fallbacks. This applies to registration, checks, and builds without
  sourcing interactive shell startup files. For other toolchain locations,
  configure the noninteractive `PATH` so both Cargo and rustc are available.
  macOS's bundled rsync is sufficient.
- **Missing target or linker:** `--check` verifies that each configured
  target has an installed `libcore`. Install targets and toolchain
  prerequisites yourself; custom build tools may need more.
- **Lockfile error:** `--locked` is the default. Run `cargo build` locally
  to create or update the workspace's `Cargo.lock`, then retry deployment.
  `cargo deploy clean` only removes build artifacts. Use `--unlocked` to
  let builders change their own copies of the lockfile.
- **Workspace locked:** another deployment or surviving remote operation
  still holds an OS lock. Let it finish, or stop that operation before
  retrying. Locks release when the owning processes exit; persistent lock
  files need no removal. Legacy `lock/` directories belong to the old cache
  layout and do not block this version.
- **Perl not found:** install the system Perl interpreter on the builder;
  its core `Fcntl` module supplies the portable locking primitive. Run
  `cargo deploy --check` to verify builder prerequisites.
- **Missing artifact:** custom build commands must emit Cargo JSON
  compiler-artifact messages with executable paths and the selected
  package's manifest path.
- **Missing build inputs on the builder:** check ignore rules and the
  exclusions above. Files generated in an excluded target directory and Git
  metadata are not synchronized.
- **Non-UTF-8 or unusual paths:** Cargo metadata and remote synchronization
  require UTF-8 paths. Source filenames containing newlines are rejected.
- **Cargo configuration outside the workspace:** toolchain overrides and
  `.cargo/config.toml` files outside the synchronized tree are not copied.
  Builders may need equivalent configuration.
- **Concurrent ordinary Cargo builds:** the local snapshot lock coordinates
  cargo-ssh-deploy invocations only, not other tools that modify the same
  artifacts.

## Known limitations

- Windows hosts are not supported.
- Path dependencies outside the workspace are rejected rather than copied.
- Builds that depend on Git metadata are not guaranteed to work.
- Installation is atomic per binary, with no package-wide transaction or
  rollback.
- There is no registry or Git URL installation, network discovery,
  compatibility inference, remote provisioning, sudo support, deployment
  history, version tracking, or artifact deduplication.

## Development

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

The test suite needs Python 3, Perl, rsync 3+, Git, and standard Unix
utilities. Tests use isolated temporary directories and mock `ssh`, `rsync`,
`cargo`, and `rustc` executables; no network hosts, SSH credentials, or
installed Rust targets are required.

Integration tests drive the command-line interface, use real rsync behind a
mock transport, include real local Cargo builds and tracked installations,
and verify terminal output in a pseudo-terminal. Lock tests cover killed
coordinators, orphaned descendants, delayed commands, and safe cache reuse
between initiators. Completion tests exercise Bash and Zsh, including real
Tab insertion in a pseudo-terminal, when those shells are installed.

The behavioral specification is
[spec/v1.txt](https://github.com/michael-grunder/cargo-deploy/blob/main/spec/v1.txt).

## License

Licensed under the MIT License. See
[LICENSE](https://github.com/michael-grunder/cargo-deploy/blob/main/LICENSE)
for details.
