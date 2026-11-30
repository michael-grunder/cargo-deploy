# cargo-deploy

Build Rust binaries once per configured builder and install them across a
private network. `cargo deploy` synchronizes your current workspace,
including uncommitted changes, builds on independent builders concurrently,
and atomically replaces destination executables. No remote agent, Git push,
project-specific deployment file, or privileged installation is needed.

## Installation and prerequisites

```sh
cargo install --path .
```

Use current stable Rust (edition 2024). Linux and macOS are supported.
The initiating machine needs Cargo for project discovery. For remote builds,
it also needs rsync and OpenSSH `ssh` and `scp` with SFTP support
(OpenSSH 9 or newer recommended). Remote builders need:

- A working Rust toolchain, the selected targets, linkers, and system libraries.
- rsync, available in the noninteractive SSH environment. Apple's bundled
  rsync 2.6.9 and openrsync are supported, as well as rsync 3+.
- SSH access with SFTP enabled for retrieving artifacts.

Deployment destinations need SSH and standard Unix utilities: `sh`, `cat`,
`mkdir`, `mktemp`, `wc`, `tr`, `chmod`, `mv`, and `rm`. Only the initiating
machine authenticates to other machines. Existing SSH aliases, agents,
identity files, ProxyJump, and multiplexing settings are used. SSH runs in
batch mode; host keys must already be trusted. No passwords are prompted for
and host-key verification remains enabled.

Local-only deployments need neither SSH nor rsync. To run the test suite,
also install Python 3, rsync 3+, Git, and standard Unix utilities. Tests use
isolated temporary directories and mock transports; no LAN hosts or SSH
credentials are needed.

## Configuration

Register a machine using its existing SSH shortcut:

```sh
cargo deploy add hydra
cargo deploy add m4
cargo deploy add pi5
```

`add` checks SSH connectivity, detects the remote OS and architecture, and
creates a destination with its own native builder. It reads the Rust host
triple from `rustc -vV` when available; it does not guess a Linux ABI from
`uname`. If Rust or Cargo is unavailable, registration still succeeds with
a prerequisite message. Without a detected Rust triple, the builder's
`target` is omitted, leaving Cargo to use its native default.

SSH resolves the shortcut's hostname, user, identity files, ports, and proxy
settings from your existing SSH configuration, including `Include` and
`Match` rules. The shortcut is saved as-is, so later SSH configuration changes
continue to apply. `add` neither edits `~/.ssh/config` nor copies private keys.

For an explicit connection or an existing shared builder:

```sh
cargo deploy add mike@192.168.1.50 --name arm-server \
  --identity-file ~/.ssh/deploy_ed25519
cargo deploy add cthulhu --builder hydra
cargo deploy --check
```

| Add option | Meaning |
| --- | --- |
| `SSH-HOST` | SSH alias or `user@host`; required. |
| `--name NAME` | Destination and new-builder name; defaults to `SSH-HOST`. |
| `-i, --identity-file PATH` | Local identity file to pass to SSH and SCP. |
| `--builder NAME` | Assign an existing builder instead of creating one. |
| `--config PATH`, `-v, --verbose` | Shared options, accepted before or after `add`. |

An explicit identity is saved as an absolute local path and used for every
phase of subsequent deployments and checks. Normal SSH identity/agent rules
still apply, as with `ssh -i`. Existing host or builder entries are never
overwritten. Choose another `--name`, specify `--builder`, or edit the file.
Matching detected architectures never automatically groups builders:
`--builder` is an explicit compatibility decision by the user.

Registration works outside a Rust project and creates the configuration
directory if needed, after a successful connection and supported OS probe.
It preserves comments and existing settings, atomically replaces the config,
and uses a persistent `config.toml.lock` sidecar to serialize additions.
Symlinked config files retain their symlink and the target file's permissions.
Failed connections, unsupported operating systems, and malformed existing
configuration leave the config unchanged. Use `--check` afterward to verify
build and installation prerequisites; `add` does not install software.

The global file is `$XDG_CONFIG_HOME/cargo-deploy/config.toml`, or
`~/.config/cargo-deploy/config.toml` when `XDG_CONFIG_HOME` is unset or empty.
This location is used on both Linux and macOS. Override it with
`--config PATH`. Outside `add`, missing configuration is an error. Malformed
configuration is always an error. cargo-deploy does not
read per-project deployment configuration.

A complete five-destination example is also in
[config.example.toml](config.example.toml):

```toml
[defaults]
install-dir = "~/.local/bin"
build-dir = "~/.cache/cargo-deploy"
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

Each builder names an independent build configuration. Its `host` is
required; `target`, `build-dir`, `command`, and `identity-file` are optional.
Omitting `target`
uses the builder's native target. `command` defaults to `["cargo", "build"]`
and accepts an executable followed by arguments, without shell evaluation.

Each destination names a `builder`. Its optional `host` defaults to the
configuration entry's name; `install-dir` overrides the default. Groups are
lists of destination names, not SSH aliases, and cannot contain other groups.
Defaults are optional and have the values shown above. Unknown fields,
unknown references, empty commands and directories, and unsafe SSH host
names are rejected throughout the configuration before any remote operation.
SSH hosts may be aliases, DNS names, IPv4, or bracketed IPv6, optionally
prefixed with `user@`; put ports and other connection options in SSH config.

Both builders and destinations accept an optional `identity-file`, naming a
file on the initiating machine. `~/` expands locally; manually configured
relative identity paths are relative to the invoking directory. Prefer
absolute paths or `~/` in hand-written configurations. Without this field,
SSH selects identities from its configuration and agent. The field cannot
be used with `host = "local"`.

Leading `~` and `~/` expand against the relevant machine's home directory.
`~otheruser` is unsupported. Relative remote directories are relative to the
SSH session's initial directory; relative local install directories are
relative to the directory where cargo-deploy was invoked. Environment
variable substitution in configured paths is not performed.

The example runs **three builds and five installations**. Two builders with
the same target remain separate jobs. Assign destinations based on actual
binary compatibility: matching architectures or target triples alone do not
ensure compatible libc, shared libraries, OS versions, or CPU features.

## Usage

Run from a package or pass a manifest:

```sh
cargo deploy
cargo deploy --host hydra --host m4
cargo deploy --group linux --host m1
cargo deploy -p my-app --bin my-app --features "tls,cli"
cargo deploy --manifest-path ../my-app/Cargo.toml --profile dev --unlocked
cargo deploy --dry-run
cargo deploy --check
cargo deploy list
cargo deploy --list-hosts --list-builders
cargo deploy --verbose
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
| `--locked` / `--unlocked` | Override lockfile policy; mutually exclusive. |
| `--manifest-path PATH` | Choose the Cargo manifest. |
| `--config PATH` | Choose the global deployment configuration. |
| `--dry-run` | Print package, binaries, builders, commands, sync paths, and destinations. |
| `--check` | Check selected machines and prerequisites. |
| `--list-hosts` / `--list-builders` | Inspect configuration without discovering a project. |
| `-v, --verbose` | Show external commands and stream compiler diagnostics. |
| `-h, --help` / `-V, --version` | Show help or version. |

`cargo deploy list` displays configured destinations in a table, with their
SSH hosts, assigned builders, Rust targets, and effective install directories.
Configured groups and their members appear below the table. It works outside
a Rust project, accepts `--config PATH`, and reads only local configuration:
it does not contact hosts or invoke Cargo. The Rust target column describes
the assigned builder; `native` means no explicit triple is configured.
Use `cargo deploy --check` to check current connectivity and prerequisites.
The existing `--list-hosts` and `--list-builders` options remain available.

With no selection, all configured destinations are selected. Host/group
unions are deduplicated. One package is deployed at a time. The current
package (or an explicit package manifest) is selected first; a virtual
workspace with one default member selects that member. An ambiguous virtual
workspace requires `--package`.

All eligible package binaries are built by default. Binaries with unmet
`required-features` are omitted; explicitly selecting one reports the missing
features. Artifact locations come from Cargo JSON messages, so custom
profiles and target layouts work. Dependency executables, examples, tests,
and build scripts are never installed. Local Cargo invocations honor `CARGO`.

`--dry-run` uses `cargo metadata --no-deps` and `cargo locate-project` to
inspect the project. It does not resolve/download dependencies, change
`Cargo.lock`, connect to hosts, build, synchronize, or create installation
directories. It still validates workspace layout and source eligibility.
`--check` and listing options work outside a Rust project. Checks are bounded
and concurrent across remote machines; they never install software or Rust
targets. A local access check briefly creates and removes a probe file in the
nearest existing destination ancestor.

Progress is line-oriented, with builder and destination names. Terminals use
Unicode status symbols (such as `✓`, `✗`, and `↻`), colored labels, and clear
section headings. Successes are green, failures red, and skipped operations
yellow; text labels remain visible regardless of color. `NO_COLOR` disables
color while retaining terminal symbols. Redirected output and `TERM=dumb`
use plain text with ASCII decoration, without ANSI escapes or animation.
The target list uses Unicode table separators in supported terminals.
Build failure diagnostics
are retained and printed; verbose mode also prints them as they arrive.
Every started job is joined. The final summary has separate build and host
result lines and counts successful/failed
builds and successful/failed/skipped destination installations, plus elapsed
time. Exit status is nonzero on any failure. One destination can contain
some updated binaries when another binary fails: atomicity is per binary,
with no package-wide transaction or rollback.

## Local and cross-compilation workflows

An explicit `host = "local"` bypasses SSH. A local builder uses the workspace
and its existing Cargo target directory; a local destination installs on the
initiating machine. Local status is never inferred from hostnames.

```toml
[builders.native]
host = "local"
# No target: use the local toolchain's native target.

[hosts.here]
host = "local"
builder = "native"
install-dir = "~/.local/bin"
```

For cross-compilation, configure an already provisioned builder:

```toml
[builders.arm-cross]
host = "hydra"
target = "aarch64-unknown-linux-gnu"
command = ["cargo", "zigbuild"]
build-dir = "~/build caches/cargo-deploy"

[hosts.pi]
builder = "arm-cross"
install-dir = "~/.local/bin"
```

cargo-deploy appends the same package, binary, profile, feature, target, and
JSON output arguments to custom commands. A custom command must accept those
arguments and produce Cargo compiler-artifact messages. Toolchain setup,
linkers, SDKs, and cross-compilation tools remain the user's responsibility.

## Synchronization, caches, and locks

Remote builders use directories beneath `build-dir`:

```text
project-<workspace-hash>-project-<builder-name-hash>/
    source/              synchronized workspace
    target/              persistent CARGO_TARGET_DIR
    lock/                held through artifact retrieval
```

The fixed hash includes the canonical local workspace path; builder names
also separate independent configurations on the same machine. Moving a
workspace or renaming a builder creates a separate cache. Source rsync uses
deletion, limited to `source/`; `target/` is a sibling and is never deleted by
synchronization. Repeated invocations reuse Cargo artifacts and rsync's
incremental transfers. Remote Cargo registry caches also remain persistent.

Source selection honors `.gitignore`, `.ignore`, and Git's ignore settings
where applicable. Tracked files remain included despite ignore rules.
Untracked, unignored files are included, without requiring Git at all.
The following are always excluded, even if tracked:

- `.git`, Cargo `target` directories, and the directory reported by Cargo
  metadata. Ordinary source modules named `target` are preserved.
- `.cargo-deploy-*` temporary paths.
- `.env*`, `.ssh`, `.aws`, `.gnupg`, `credentials`, `credentials.toml`,
  `id_rsa`, `id_ed25519`, `*.pem`, and `*.key`.

Manifests and declared target sources excluded by these rules cause an
explicit error. Arbitrary build-script inputs cannot be inferred: make them
eligible source files, and keep secrets outside synchronized inputs. These
filename rules are conservative exclusions, not a general secret detector.
Only symlinks to included files inside the workspace are synchronized;
directory symlinks and links outside it are rejected. External local path
dependencies are rejected before execution, including transitive path edges
and workspace patches. Source files should remain stable during an invocation;
concurrent editing is not a filesystem snapshot.

A remote atomic `mkdir` lock prevents overlapping invocations from syncing
or building in the same source directory. Contention fails clearly instead
of waiting indefinitely. Completion markers ensure that a lost SSH session
cannot release the lock while remote work might still be running. Normal
build failures release it; killed processes or uncertain remote failures may
leave a stale lock. Local cargo-deploy builds sharing a target directory use
an OS file lock through artifact snapshotting.

Remote artifacts are retrieved to a coordinator temporary directory using
SFTP-mode `scp`. Destinations receive bytes over SSH into unique temporary
files in their installation directories. The byte count and permissions are
checked before an atomic rename; failed transfers keep the previous
executable. Local installation also stages in the destination directory.
Cargo installation bookkeeping is untouched.

## Troubleshooting and limitations

- **Authentication or unknown host key:** establish trusted SSH access first
  using your existing SSH configuration, then run `cargo deploy --check`.
  Batch operations cannot ask for passwords or trust new hosts interactively.
- **Cargo/rsync missing over SSH:** remote commands prepend
  `${CARGO_HOME:-$HOME/.cargo}/bin`, `~/.local/bin`, `/opt/homebrew/bin`, and
  `/usr/local/bin` to PATH. Interactive shell startup files are not sourced.
  Set up noninteractive PATH or give `command` an absolute executable path.
  The bundled macOS rsync is sufficient; `--protect-args` is not required.
- **Missing target or linker:** `--check` tests explicitly configured targets
  for an installed `libcore`. Install the target and toolchain prerequisites
  yourself; custom build tools may have additional requirements.
- **Lockfile error:** the default is `--locked`. Generate/update Cargo.lock
  yourself, or opt into `--unlocked`. Remote lockfile changes stay remote.
- **Stale workspace lock:** inspect the exact builder directory in the error
  or dry-run plan. Verify that no cargo-deploy, Cargo, or rsync operation is
  using it, then remove only `lock/sync-complete`, `lock/build-complete`, and
  the empty `lock` directory. Never remove a lock simply because it is old.
- **Missing artifact:** custom build commands must emit Cargo JSON artifact
  messages with executable paths and the selected package's manifest path.
- **Build inputs missing:** check ignore rules and exclusions. Files generated
  inside an excluded target directory and Git metadata are not synchronized.
  Builds depending on Git metadata are not guaranteed to work.
- **Non-UTF-8 paths:** local paths use OS path types, but Cargo metadata and
  remote synchronization require UTF-8 paths. Newlines in source filenames
  are unsupported by the rsync filter inventory and produce an error.
- **Cargo configuration outside the workspace:** toolchain overrides and
  `.cargo/config.toml` files outside the synchronized tree are not copied.
  Host-specific absolute paths may need equivalent configuration on builders.
- **Concurrent ordinary Cargo builds:** the local snapshot lock coordinates
  cargo-deploy invocations, not unrelated tools that change the same artifact
  after Cargo releases its own cache lock.

There is no support for Windows hosts, external path-dependency copying,
registry/Git-URL installs, automatic network discovery, automatic compatibility
inference, remote provisioning, sudo, deployment history, version tracking,
artifact deduplication, or distributed rollback.

## Development

```sh
cargo fmt --all -- --check
cargo check --workspace --all-targets --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

Unit and CLI integration tests cover selection, planning, quoting, artifact
filtering, caches, concurrent builders, failure isolation, atomic installs,
stale locks, feature requirements, registration, identity propagation, target
listings, and dry runs. Pseudo-terminal tests verify color and plain-output
behavior. The CLI tests use real
rsync for filesystem semantics behind a mock transport, and include a real
local Cargo build. The behavioral specification is [spec/v1.txt](spec/v1.txt).
