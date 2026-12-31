#![warn(clippy::all, clippy::nursery, clippy::pedantic)]
#![cfg(unix)]

use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::Value;
use tempfile::TempDir;

struct Fixture {
    _temporary: TempDir,
    root: PathBuf,
    project: PathBuf,
    tools: PathBuf,
    config: PathBuf,
    log: PathBuf,
    remotes: PathBuf,
}

impl Fixture {
    fn new(configuration: &str) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("spaces ' $;meta");
        let project = root.join("project");
        let tools = root.join("tools");
        let config = root.join("config.toml");
        let log = root.join("commands.jsonl");
        let remotes = root.join("remotes");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::create_dir_all(&tools).unwrap();
        fs::create_dir_all(&remotes).unwrap();
        fs::write(project.join("Cargo.toml"), "[package]\nname='app'\nversion='0.1.0'\nedition='2024'\n[features]\nextra=[]\n[[bin]]\nname='gated'\npath='src/main.rs'\nrequired-features=['extra']\n[[bin]]\nname='app'\npath='src/main.rs'\n").unwrap();
        fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(&config, configuration).unwrap();
        fs::write(&log, "").unwrap();
        for name in ["cargo", "ssh", "scp", "rsync", "uname", "rustc"] {
            let file = tools.join(name);
            fs::write(&file, include_str!("fixtures/tool.py")).unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        Self {
            _temporary: temporary,
            root,
            project,
            tools,
            config,
            log,
            remotes,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-deploy"));
        let mut path = vec![self.tools.clone()];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        command
            .current_dir(&self.project)
            .args(["deploy", "--config"])
            .arg(&self.config)
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("CARGO", self.tools.join("cargo"))
            .env("REAL_CARGO", env!("CARGO"))
            .env("REAL_RUSTC", executable("rustc"))
            .env("REAL_RSYNC", executable("rsync"))
            .env("MOCK_LOG", &self.log)
            .env("MOCK_REMOTES", &self.remotes)
            .env("NO_COLOR", "1")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("MOCK_BARRIER");
        command
    }

    fn events(&self, tool: &str) -> Vec<Value> {
        fs::read_to_string(&self.log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|value| value["tool"] == tool)
            .collect()
    }

    fn retrievals(&self) -> usize {
        self.events("ssh")
            .iter()
            .filter(|event| {
                let script = event["args"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()
                    .as_str()
                    .unwrap();
                script.contains(" -- run ") && script.contains("cat ")
            })
            .count()
    }

    fn output(&self, arguments: &[&str]) -> Output {
        self.command().args(arguments).output().unwrap()
    }

    fn installed(&self, host: &str, bin: &str) -> PathBuf {
        self.remotes.join(host).join("bin space ' $;meta").join(bin)
    }

    fn pty_command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new("python3");
        let mut path = vec![self.tools.clone()];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        command
            .current_dir(&self.project)
            .args([
                "-c",
                include_str!("fixtures/terminal.py"),
                env!("CARGO_BIN_EXE_cargo-deploy"),
                "deploy",
                "--config",
            ])
            .arg(&self.config)
            .args(arguments)
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("CARGO", self.tools.join("cargo"))
            .env("REAL_CARGO", env!("CARGO"))
            .env("REAL_RUSTC", executable("rustc"))
            .env("REAL_RSYNC", executable("rsync"))
            .env("MOCK_LOG", &self.log)
            .env("MOCK_REMOTES", &self.remotes)
            .env("TERM", "xterm-256color")
            .env("COLUMNS", "100")
            .env_remove("NO_COLOR")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("MOCK_BARRIER");
        command
    }
}

fn executable(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("tests require {name}"))
}

fn assert_ok(output: &Output) {
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn renamed_binary_runs_directly_and_as_a_cargo_subcommand() {
    let binary = PathBuf::from(env!("CARGO_BIN_EXE_cargo-deploy"));
    let mut path = vec![binary.parent().unwrap().to_path_buf()];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    for (option, expected) in [
        ("--help", "Usage: cargo-deploy"),
        (
            "--version",
            concat!("cargo deploy ", env!("CARGO_PKG_VERSION")),
        ),
    ] {
        let direct = Command::new(&binary).arg(option).output().unwrap();
        assert_ok(&direct);
        let cargo = Command::new(env!("CARGO"))
            .args(["deploy", option])
            .env("PATH", std::env::join_paths(&path).unwrap())
            .output()
            .unwrap();
        assert_ok(&cargo);
        assert_eq!(direct.stdout, cargo.stdout);
        assert!(String::from_utf8_lossy(&cargo.stdout).contains(expected));
    }
}

#[test]
fn default_config_uses_the_renamed_directory() {
    let temporary = tempfile::tempdir().unwrap();
    for xdg in [Some("xdg"), None] {
        let base = temporary.path().join(xdg.unwrap_or(".config"));
        let config = base.join("cargo-ssh-deploy/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(config, "").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-deploy"));
        command.arg("list").env("HOME", temporary.path());
        if xdg.is_some() {
            command.env("XDG_CONFIG_HOME", &base);
        } else {
            command.env_remove("XDG_CONFIG_HOME");
        }
        let output = command.output().unwrap();
        assert_ok(&output);
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("cargo deploy add")
        );
    }
}

const REMOTE: &str = r#"
[defaults]
install-dir = "~/bin space ' $;meta"
build-dir = "~/cache space ' $;meta"
[builders.one]
host = "builder1"
[hosts.a]
builder = "one"
host = "dest1"
[hosts.b]
builder = "one"
host = "dest2"
[groups]
both = ["a", "b"]
"#;

#[test]
fn automatic_remote_install_directories_are_selected_per_destination() {
    let fixture = Fixture::new(
        "[builders.one]\nhost='builder1'\n[hosts.a]\nbuilder='one'\n[hosts.b]\nbuilder='one'\n[hosts.c]\nbuilder='one'",
    );
    let cargo_home = fixture.remotes.join("a");
    fs::create_dir_all(cargo_home.join(".cargo/bin")).unwrap();
    // A broken fallback must not affect the preferred Cargo directory.
    fs::write(cargo_home.join(".local"), "not a directory").unwrap();
    let file_home = fixture.remotes.join("c");
    fs::create_dir_all(file_home.join(".cargo")).unwrap();
    fs::write(file_home.join(".cargo/bin"), "not a directory").unwrap();

    for args in [vec!["list"], vec!["--dry-run"]] {
        let output = fixture.output(&args);
        assert_ok(&output);
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("auto (~/.cargo/bin if present, else ~/.local/bin)")
        );
    }
    assert_eq!(fixture.events("ssh"), [] as [Value; 0]);
    assert_ok(&fixture.output(&["--check"]));
    assert!(!fixture.remotes.join("b/.local/bin").exists());
    let output = fixture.output(&[]);
    assert_ok(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    for (host, directory) in [
        ("a", ".cargo/bin"),
        ("b", ".local/bin"),
        ("c", ".local/bin"),
    ] {
        let installed = fixture.remotes.join(host).join(directory).join("app");
        assert_eq!(
            fs::read_to_string(&installed).unwrap(),
            "built on builder1\n"
        );
        assert!(stdout.contains(installed.to_str().unwrap()));
    }
    assert!(!fixture.remotes.join("b/.cargo/bin").exists());
    assert_eq!(
        fs::read_to_string(file_home.join(".cargo/bin")).unwrap(),
        "not a directory"
    );

    // Installation errors in the chosen directory never trigger a fallback.
    fs::remove_file(cargo_home.join(".cargo/bin/app")).unwrap();
    fs::create_dir(cargo_home.join(".cargo/bin/app")).unwrap();
    let output = fixture.output(&["--host", "a"]);
    assert!(!output.status.success());
    assert_eq!(
        fs::read_to_string(cargo_home.join(".local")).unwrap(),
        "not a directory"
    );
}

#[test]
fn explicit_install_directories_override_automatic_selection() {
    let fixture = Fixture::new(
        "[defaults]\ninstall-dir='~/.local/bin'\n[builders.one]\nhost='builder1'\n[hosts.a]\nbuilder='one'\n[hosts.b]\nbuilder='one'\ninstall-dir='~/.cargo/bin'",
    );
    fs::create_dir_all(fixture.remotes.join("a/.cargo/bin")).unwrap();
    assert_ok(&fixture.output(&["--check"]));
    assert_ok(&fixture.output(&[]));
    assert!(fixture.remotes.join("a/.local/bin/app").is_file());
    assert!(!fixture.remotes.join("a/.cargo/bin/app").exists());
    assert!(fixture.remotes.join("b/.cargo/bin/app").is_file());
    assert!(!fixture.remotes.join("b/.local/bin").exists());
}

#[test]
fn automatic_local_install_directories_use_the_local_home() {
    for cargo_bin in ["directory", "missing", "file"] {
        let fixture = Fixture::new(
            "[builders.one]\nhost='local'\n[hosts.here]\nbuilder='one'\nhost='local'",
        );
        let home = fixture.root.join("isolated home");
        fs::create_dir_all(home.join(".cargo")).unwrap();
        let selected = if cargo_bin == "directory" {
            fs::create_dir(home.join(".cargo/bin")).unwrap();
            fs::write(home.join(".local"), "not a directory").unwrap();
            ".cargo/bin"
        } else {
            if cargo_bin == "file" {
                fs::write(home.join(".cargo/bin"), "not a directory").unwrap();
            }
            ".local/bin"
        };
        let original_home = PathBuf::from(std::env::var_os("HOME").unwrap());
        for args in [vec!["--dry-run"], vec!["--check"], vec![]] {
            let output = fixture
                .command()
                .args(&args)
                .env("HOME", &home)
                .env(
                    "CARGO_HOME",
                    std::env::var_os("CARGO_HOME").unwrap_or_else(|| {
                        original_home.join(".cargo").into_os_string()
                    }),
                )
                .env(
                    "RUSTUP_HOME",
                    std::env::var_os("RUSTUP_HOME").unwrap_or_else(|| {
                        original_home.join(".rustup").into_os_string()
                    }),
                )
                .output()
                .unwrap();
            assert_ok(&output);
            if args.is_empty() {
                assert_eq!(
                    fs::read_to_string(home.join(selected).join("app"))
                        .unwrap(),
                    "built on local\n"
                );
            } else {
                assert!(!home.join(selected).join("app").exists());
            }
        }
        assert_eq!(fixture.events("ssh"), [] as [Value; 0]);
    }
}

fn remote_workspace(fixture: &Fixture, host: &str) -> PathBuf {
    fs::read_dir(fixture.remotes.join(host).join("cache space ' $;meta"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

#[test]
fn clean_selects_builders_and_preserves_sources_and_installed_binaries() {
    let fixture = Fixture::new(&format!(
        "{REMOTE}\n[builders.two]\nhost='builder2'\n[hosts.c]\nbuilder='two'\nhost='dest3'\n"
    ));
    assert_ok(&fixture.output(&[]));
    let one = remote_workspace(&fixture, "builder1");
    let two = remote_workspace(&fixture, "builder2");
    let unrelated = one.parent().unwrap().join("other-workspace/target");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), "unrelated cache").unwrap();
    fs::create_dir_all(one.join("target/debug/deps")).unwrap();
    fs::write(one.join("target/debug/deps/large"), "artifact").unwrap();
    assert_ok(&fixture.output(&["clean", "--host", "a", "--group", "both"]));
    assert!(!one.join("target").exists());
    assert!(!one.join("lock").exists());
    assert!(one.join("source/src/main.rs").exists());
    assert!(two.join("target/cache-marker").exists());
    assert!(unrelated.join("keep").exists());
    for host in ["dest1", "dest2", "dest3"] {
        assert!(fixture.installed(host, "app").exists());
    }
    let clean_commands = fixture
        .events("ssh")
        .into_iter()
        .filter(|event| {
            event["args"].as_array().unwrap().iter().any(|arg| {
                arg.as_str()
                    .is_some_and(|arg| arg.contains("rm -rf ./target"))
            })
        })
        .count();
    assert_eq!(clean_commands, 1);
    assert_ok(&fixture.output(&["clean"]));
    assert!(!two.join("target").exists());
    assert_ok(&fixture.output(&["--host", "a"]));
    assert!(one.join("target/cache-marker").exists());
}

#[test]
fn clean_dry_run_and_invalid_arguments_make_no_remote_changes() {
    let fixture = Fixture::new(REMOTE);
    for args in [
        vec!["clean", "--host", "unknown"],
        vec!["clean", "--profile", "release"],
        vec!["--host", "a", "clean"],
    ] {
        assert!(!fixture.output(&args).status.success());
    }
    assert_eq!(fixture.events("cargo"), Vec::<Value>::new());
    let output = fixture
        .command()
        .current_dir(&fixture.root)
        .args(["clean", "--dry-run", "--manifest-path"])
        .arg(fixture.project.join("Cargo.toml"))
        .output()
        .unwrap();
    assert_ok(&output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("would clean"));
    assert!(text.contains("/target"));
    for tool in ["ssh", "scp", "rsync"] {
        assert_eq!(fixture.events(tool), Vec::<Value>::new());
    }
    assert!(!fixture.project.join("target").exists());
    assert!(!fixture.project.join("Cargo.lock").exists());
}

#[test]
fn clean_refuses_locked_and_symlinked_remote_caches_but_continues_others() {
    let fixture = Fixture::new(&format!(
        "{REMOTE}\n[builders.two]\nhost='builder2'\n[hosts.c]\nbuilder='two'\nhost='dest3'\n"
    ));
    assert_ok(&fixture.output(&[]));
    let one = remote_workspace(&fixture, "builder1");
    let two = remote_workspace(&fixture, "builder2");
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(one.join(".deploy-reservation"))
        .unwrap();
    lock.lock().unwrap();
    let output = fixture.output(&["clean"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("workspace locked")
    );
    assert!(one.join("target/cache-marker").exists());
    assert!(!two.join("target").exists());
    drop(lock);
    let saved = one.join("saved-target");
    fs::rename(one.join("target"), &saved).unwrap();
    std::os::unix::fs::symlink(&saved, one.join("target")).unwrap();
    assert!(!fixture.output(&["clean", "--host", "a"]).status.success());
    assert!(saved.join("cache-marker").exists());
    assert!(!one.join("lock").exists());
}

#[test]
fn failed_remote_deletion_releases_lock_and_allows_retry() {
    let fixture = Fixture::new(REMOTE);
    assert_ok(&fixture.output(&[]));
    let directory = remote_workspace(&fixture, "builder1");
    let rm = fixture.tools.join("rm");
    fs::write(
        &rm,
        "#!/bin/sh\nif [ \"$1\" = '-rf' ]; then echo 'controlled deletion failure' >&2; exit 1; fi\nexec /bin/rm \"$@\"\n",
    ).unwrap();
    fs::set_permissions(&rm, fs::Permissions::from_mode(0o755)).unwrap();
    let output = fixture.output(&["clean"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("controlled deletion failure")
    );
    assert!(directory.join("target/cache-marker").exists());
    assert!(!directory.join("lock").exists());
    fs::remove_file(rm).unwrap();
    assert_ok(&fixture.output(&["clean"]));
    assert!(!directory.join("target").exists());
}

#[test]
fn lost_clean_session_does_not_leave_a_permanent_lock() {
    let fixture = Fixture::new(REMOTE);
    assert_ok(&fixture.output(&[]));
    let directory = remote_workspace(&fixture, "builder1");
    let output = fixture
        .command()
        .arg("clean")
        .env("LOSE_CLEAN", "builder1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(directory.join("target/cache-marker").exists());
    assert_ok(&fixture.output(&[]));
}

#[test]
fn clean_local_cache_is_shared_and_honors_cargo_target_directory() {
    let fixture = Fixture::new(
        "[builders.one]\nhost='local'\n[builders.two]\nhost='local'\n[hosts.a]\nbuilder='one'\nhost='local'\ninstall-dir='installed'\n[hosts.b]\nbuilder='two'\nhost='local'\ninstall-dir='installed'",
    );
    let target = fixture.root.join("custom target ' $;meta");
    let run = |args: &[&str]| {
        fixture
            .command()
            .args(args)
            .env("CARGO_TARGET_DIR", &target)
            .output()
            .unwrap()
    };
    assert_ok(&run(&["--host", "a"]));
    assert!(target.join("cache-marker").exists());
    assert_ok(&run(&["clean", "--dry-run"]));
    assert!(target.join("cache-marker").exists());
    let output = run(&["clean"]);
    assert_ok(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout)
            .matches("cleaned")
            .count(),
        1
    );
    assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
    assert!(target.join(".cargo-deploy.lock").exists());
    assert!(fixture.project.join("installed/app").exists());
    assert_ok(&run(&["clean"]));
    for tool in ["ssh", "scp", "rsync"] {
        assert_eq!(fixture.events(tool), Vec::<Value>::new());
    }
}

#[test]
fn clean_works_at_a_virtual_workspace_without_selecting_a_binary_package() {
    let fixture = Fixture::new(REMOTE);
    fs::write(
        fixture.project.join("Cargo.toml"),
        "[workspace]\nmembers=['first', 'second']\nresolver='3'\n",
    )
    .unwrap();
    for name in ["first", "second"] {
        let package = fixture.project.join(name);
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(
            package.join("Cargo.toml"),
            format!(
                "[package]\nname='{name}'\nversion='0.1.0'\nedition='2024'\n"
            ),
        )
        .unwrap();
        fs::write(package.join("src/lib.rs"), "").unwrap();
    }
    assert_ok(&fixture.output(&["clean"]));
    let directory = remote_workspace(&fixture, "builder1");
    assert!(!directory.join("target").exists());
    assert!(!directory.join("lock").exists());
    assert_eq!(fixture.events("rsync"), Vec::<Value>::new());
    assert!(
        fixture
            .events("cargo")
            .iter()
            .all(|event| event["args"][0] == "metadata")
    );
}

#[test]
fn shares_build_syncs_worktree_preserves_cache_and_replaces_atomically() {
    check_remote_sync(false);
}

#[test]
fn legacy_rsync_syncs_safely_without_protected_args() {
    check_remote_sync(true);
}

fn check_remote_sync(legacy: bool) {
    let fixture = Fixture::new(REMOTE);
    let deploy = |arguments: &[&str]| {
        let mut command = fixture.command();
        if legacy {
            command.env("MOCK_LEGACY_RSYNC", "1");
        }
        command
            .args(arguments)
            .env("RSYNC_PROTECT_ARGS", "1")
            .output()
            .unwrap()
    };
    assert_ok(&deploy(&["--check"]));
    fs::write(fixture.project.join("uncommitted.txt"), "current change")
        .unwrap();
    fs::write(fixture.project.join("deleted.txt"), "delete later").unwrap();
    fs::write(fixture.project.join("later-ignored.txt"), "ignore later")
        .unwrap();
    fs::create_dir(fixture.project.join("src/target")).unwrap();
    fs::write(
        fixture.project.join("src/target/mod.rs"),
        "// source, not cache",
    )
    .unwrap();
    fs::write(fixture.project.join(".gitignore"), "ignored.txt\n").unwrap();
    fs::write(fixture.project.join("ignored.txt"), "ignore me").unwrap();
    fs::write(fixture.project.join(".env"), "secret").unwrap();
    for name in ["bracket[.txt", "question?.txt", "star*.txt", "slash\\.txt"] {
        fs::write(fixture.project.join(name), name).unwrap();
    }
    assert_ok(&deploy(&["--host", "a", "--group", "both"]));
    let builds = fixture
        .events("cargo")
        .into_iter()
        .filter(|e| e["args"][0] == "build")
        .count();
    assert_eq!(builds, 1);
    assert_eq!(fixture.retrievals(), 1);
    for host in ["dest1", "dest2"] {
        assert_eq!(
            fs::read_to_string(fixture.installed(host, "app")).unwrap(),
            "built on builder1\n"
        );
        assert!(!fixture.installed(host, "gated").exists());
        assert_ne!(
            fs::metadata(fixture.installed(host, "app"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
    }
    let cache = fixture.remotes.join("builder1/cache space ' $;meta");
    let project = fs::read_dir(cache).unwrap().next().unwrap().unwrap().path();
    let source = project.join("source");
    assert!(source.join("uncommitted.txt").exists());
    assert!(source.join("later-ignored.txt").exists());
    assert!(source.join("src/target/mod.rs").exists());
    assert!(!source.join("ignored.txt").exists());
    assert!(!source.join(".env").exists());
    for name in ["bracket[.txt", "question?.txt", "star*.txt", "slash\\.txt"] {
        assert!(source.join(name).exists(), "{name}");
    }
    let old = fs::File::open(fixture.installed("dest1", "app")).unwrap();
    fs::remove_file(fixture.project.join("deleted.txt")).unwrap();
    fs::write(
        fixture.project.join(".gitignore"),
        "ignored.txt\nlater-ignored.txt\n",
    )
    .unwrap();
    fs::write(source.join(".env"), "stale excluded file").unwrap();
    fs::write(project.join("target/keep-this"), "cached").unwrap();
    assert_ok(&deploy(&["--features", "extra"]));
    assert!(!source.join("deleted.txt").exists());
    assert!(!source.join("later-ignored.txt").exists());
    assert!(!source.join(".env").exists());
    assert!(project.join("target/keep-this").exists());
    assert!(!project.join("lock").exists());
    assert_eq!(std::io::read_to_string(old).unwrap(), "built on builder1\n");
    assert!(fixture.installed("dest1", "gated").exists());
}

#[test]
fn dry_run_has_no_remote_calls_or_lockfile_changes() {
    let fixture = Fixture::new(REMOTE);
    let output = fixture.output(&["--dry-run"]);
    assert_ok(&output);
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "app",
        "native",
        "--locked",
        "Sync:",
        "Install a",
        "Install b",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    for tool in ["ssh", "scp", "rsync"] {
        assert_eq!(fixture.events(tool), Vec::<Value>::new());
    }
    assert!(!fixture.project.join("Cargo.lock").exists());
    assert!(!fixture.project.join("target").exists());
    assert!(fs::read_dir(&fixture.remotes).unwrap().next().is_none());
    assert!(
        fixture
            .events("cargo")
            .iter()
            .all(|e| e["args"][0] != "build")
    );
}

#[test]
fn independent_builds_reach_barrier_before_either_finishes() {
    let config = format!(
        "{REMOTE}\n[builders.two]\nhost='builder2'\n[hosts.c]\nbuilder='two'\nhost='dest3'\n{LOCAL_INSTALL}"
    );
    let fixture = Fixture::new(&config);
    let (sender, receiver) = mpsc::channel();
    let mut readers = Vec::new();
    let mut releases = Vec::new();
    for host in ["builder1", "builder2", "local"] {
        let ready = fixture.root.join(format!("{host}-ready"));
        let release = fixture.root.join(format!("{host}-release"));
        assert!(
            Command::new("mkfifo")
                .arg(&ready)
                .arg(&release)
                .status()
                .unwrap()
                .success()
        );
        let mut ready = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(ready)
            .unwrap();
        releases.push(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(release)
                .unwrap(),
        );
        let sender = sender.clone();
        readers.push(thread::spawn(move || {
            let mut byte = [0];
            ready.read_exact(&mut byte).unwrap();
            sender.send(byte).unwrap();
        }));
    }
    let mut child = fixture
        .command()
        .env("MOCK_BARRIER", &fixture.root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..3 {
        if receiver.recv_timeout(Duration::from_secs(20)).is_err() {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "builders did not run concurrently: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    for mut release in releases {
        release.write_all(b"G").unwrap();
    }
    for reader in readers {
        reader.join().unwrap();
    }
    assert_ok(&child.wait_with_output().unwrap());
    assert_eq!(
        fixture
            .events("cargo")
            .iter()
            .filter(|e| e["args"][0] == "build")
            .count(),
        2
    );
    assert!(fixture.installed("dest3", "app").exists());
    assert!(fixture.project.join("cargo-install/bin/app").exists());
    assert_eq!(
        fixture
            .events("cargo")
            .iter()
            .filter(|event| event["args"][0] == "install")
            .count(),
        1
    );
}

#[test]
fn interrupted_coordinator_cannot_unlock_a_running_remote_build() {
    let fixture = Fixture::new(REMOTE);
    let ready = fixture.root.join("builder1-ready");
    let release = fixture.root.join("builder1-release");
    assert!(
        Command::new("mkfifo")
            .arg(&ready)
            .arg(&release)
            .status()
            .unwrap()
            .success()
    );
    let ready = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(ready)
        .unwrap();
    let mut release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(release)
        .unwrap();
    let mut child = fixture
        .command()
        .env("MOCK_BARRIER", &fixture.root)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut byte = [0];
        let mut ready = ready;
        ready.read_exact(&mut byte).unwrap();
        sender.send(byte).unwrap();
    });
    assert!(receiver.recv_timeout(Duration::from_secs(20)).is_ok());
    child.kill().unwrap();
    child.wait().unwrap();
    let directory = remote_workspace(&fixture, "builder1");
    let syncs = fixture.events("rsync").len();
    let retry = fixture.output(&[]);
    assert!(!retry.status.success());
    assert!(
        String::from_utf8_lossy(&retry.stdout).contains("workspace locked")
    );
    assert_eq!(fixture.events("rsync").len(), syncs);
    let clean = fixture.output(&["clean"]);
    assert!(!clean.status.success());
    assert!(
        String::from_utf8_lossy(&clean.stdout).contains("workspace locked")
    );
    release.write_all(b"G").unwrap();
    reader.join().unwrap();
    // Wait on the actual locks, not sleeps or PID-based guesses. This also
    // proves the abandoned processes release their descriptors automatically.
    for name in [".deploy-reservation", ".deploy-operation"] {
        let file = fs::OpenOptions::new()
            .write(true)
            .open(directory.join(name))
            .unwrap();
        file.lock().unwrap();
    }
    assert_ok(&fixture.output(&[]));
    assert!(fixture.installed("dest1", "app").exists());
}

#[test]
fn alternate_coordinators_reuse_cache_without_touching_legacy_locks() {
    let mut fixture = Fixture::new(REMOTE);
    assert_ok(&fixture.output(&[]));
    let workspace = remote_workspace(&fixture, "builder1");
    let name = workspace.file_name().unwrap().to_str().unwrap();
    let legacy = workspace.with_file_name(name.strip_prefix("v2-").unwrap());
    fs::create_dir_all(legacy.join("lock")).unwrap();
    fs::write(legacy.join("untouched"), "legacy work").unwrap();
    // Different coordinator configs selecting the same checkout and builder
    // must resolve the same protected cache, independently of config location.
    let second = fixture.root.join("another-machine.toml");
    fs::write(&second, REMOTE.replace("dest2", "dest3")).unwrap();
    fs::write(workspace.join("target/reuse-marker"), "keep").unwrap();
    fs::write(fixture.project.join("from-second-machine"), "new source")
        .unwrap();
    fixture.config = second;
    let output = fixture.output(&[]);
    assert_ok(&output);
    assert!(workspace.join("source/from-second-machine").exists());
    assert!(workspace.join("target/reuse-marker").exists());
    assert!(fixture.installed("dest3", "app").exists());
    assert!(legacy.join("lock").exists());
    assert_eq!(
        fs::read_to_string(legacy.join("untouched")).unwrap(),
        "legacy work"
    );
}

#[test]
fn build_failure_skips_only_its_destinations_and_releases_lock() {
    let fixture = Fixture::new(&format!(
        "{REMOTE}\n[builders.two]\nhost='builder2'\n[hosts.c]\nbuilder='two'\nhost='dest3'"
    ));
    let output = fixture
        .command()
        .env("FAIL_BUILD", "builder1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("controlled compiler diagnostic"));
    assert!(text.contains("2 skipped"));
    assert!(fixture.installed("dest3", "app").exists());
    assert!(!fixture.installed("dest1", "app").exists());
    assert_ok(&fixture.output(&[]));
}

#[test]
fn destination_failure_and_truncated_upload_preserve_previous_binary() {
    let fixture = Fixture::new(REMOTE);
    let destination = fixture.installed("dest1", "app");
    fs::create_dir_all(destination.parent().unwrap()).unwrap();
    fs::write(&destination, "old executable").unwrap();
    for fault in ["FAIL_INSTALL", "TRUNCATE_INSTALL"] {
        let output = fixture.command().env(fault, "dest1").output().unwrap();
        assert!(!output.status.success());
        assert_eq!(fs::read_to_string(&destination).unwrap(), "old executable");
        assert!(fixture.installed("dest2", "app").exists());
        assert_eq!(
            fs::read_dir(destination.parent().unwrap()).unwrap().count(),
            1
        );
    }
}

#[test]
fn unknown_selection_and_invalid_global_config_fail_before_discovery() {
    let fixture = Fixture::new(REMOTE);
    assert!(!fixture.output(&["--host", "missing"]).status.success());
    assert_eq!(fixture.events("cargo"), Vec::<Value>::new());
    fs::write(
        &fixture.config,
        format!("{REMOTE}\n[hosts.unselected]\nbuilder='missing'"),
    )
    .unwrap();
    assert!(!fixture.output(&["--host", "a"]).status.success());
    assert_eq!(fixture.events("cargo"), Vec::<Value>::new());
}

#[test]
fn local_builder_and_destination_use_no_remote_tools() {
    let fixture = Fixture::new(
        "[builders.local]\nhost='local'\n[hosts.here]\nbuilder='local'\nhost='local'\ninstall-dir='installed'",
    );
    let output = fixture.output(&[]);
    assert_ok(&output);
    assert!(fixture.project.join("installed/app").exists());
    for tool in ["ssh", "scp", "rsync"] {
        assert_eq!(fixture.events(tool), Vec::<Value>::new());
    }
    assert!(fixture.project.join("target/cache-marker").exists());
}

#[test]
fn checks_and_listing_work_without_a_project() {
    let fixture = Fixture::new(REMOTE);
    let output = fixture
        .command()
        .current_dir(&fixture.root)
        .arg("--check")
        .output()
        .unwrap();
    assert_ok(&output);
    assert_eq!(fixture.events("cargo"), Vec::<Value>::new());
    let output = fixture
        .command()
        .current_dir(&fixture.root)
        .args(["--list-hosts", "--list-builders"])
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .contains("builder1")
    );
}

#[test]
fn check_reports_a_rust_target_missing_from_the_builder_toolchain() {
    let fixture = Fixture::new(
        "[builders.one]\nhost='builder1'\ntarget='aarch64-unknown-none'\n[hosts.a]\nbuilder='one'",
    );
    let output = fixture.output(&["--check"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("Rust target aarch64-unknown-none is not installed")
    );
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("1 environment checks failed")
    );
}

#[test]
fn required_features_and_external_dependencies_are_checked_before_remote_work()
{
    let fixture = Fixture::new(REMOTE);
    let output = fixture.output(&["--dry-run", "--bin", "gated"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("requires features")
    );
    assert_ok(&fixture.output(&[
        "--dry-run",
        "--bin",
        "gated",
        "--all-features",
    ]));
    let external = fixture.root.join("outside");
    fs::create_dir_all(external.join("src")).unwrap();
    fs::write(
        external.join("Cargo.toml"),
        "[package]\nname='outside'\nversion='0.1.0'\n[workspace]",
    )
    .unwrap();
    fs::write(external.join("src/lib.rs"), "").unwrap();
    let mut manifest = fs::OpenOptions::new()
        .append(true)
        .open(fixture.project.join("Cargo.toml"))
        .unwrap();
    writeln!(manifest, "[dependencies]\noutside={{path='../outside'}}")
        .unwrap();
    let output = fixture.output(&["--dry-run"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("outside synchronized workspace")
    );
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
}

#[test]
fn real_cargo_can_build_and_install_locally() {
    let fixture = Fixture::new(
        "[builders.local]\nhost='local'\n[hosts.here]\nbuilder='local'\nhost='local'\ninstall-dir='installed'",
    );
    let output = fixture
        .command()
        .env("CARGO", env!("CARGO"))
        .args(["--unlocked", "--profile", "dev"])
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(
        Command::new(fixture.project.join("installed/app"))
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
}

const LOCAL_INSTALL: &str = "[local]\nenabled=true\nroot='cargo-install'";

#[test]
fn local_cargo_install_dry_run_selection_and_options() {
    let fixture = Fixture::new(&format!("{REMOTE}\n{LOCAL_INSTALL}"));
    let output = fixture.output(&[
        "--host",
        "local",
        "--dry-run",
        "--bin",
        "gated",
        "--features",
        "extra",
        "--no-default-features",
        "--all-features",
        "--profile",
        "dev",
        "--unlocked",
    ]);
    assert_ok(&output);
    let text = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "install",
        "--path",
        "--root",
        "--bin",
        "gated",
        "--features",
        "extra",
        "--all-features",
        "--no-default-features",
        "--profile",
        "dev",
        "cargo-install/bin/gated",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    assert!(!text.contains("--package"));
    assert!(!text.contains("--locked"));
    assert!(!text.contains("Builder one"));
    assert!(!fixture.project.join("cargo-install").exists());
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
    assert!(
        fixture
            .events("cargo")
            .iter()
            .all(|event| event["args"][0] != "install"
                && event["args"][0] != "build")
    );

    assert_ok(&fixture.output(&["--host", "a"]));
    assert!(!fixture.project.join("cargo-install").exists());
    assert!(
        !fixture
            .events("cargo")
            .iter()
            .any(|event| event["args"][0] == "install")
    );
    assert_ok(&fixture.output(&["--host", "local"]));
    let events = fixture.events("cargo");
    let install = events
        .iter()
        .find(|event| event["args"][0] == "install")
        .unwrap();
    assert!(
        install["args"]
            .as_array()
            .unwrap()
            .contains(&Value::from("--locked"))
    );
    assert_eq!(
        fs::read_to_string(fixture.project.join("cargo-install/bin/app"))
            .unwrap(),
        "installed by cargo\n"
    );
}

#[test]
fn local_install_failure_does_not_cancel_remote_deployment() {
    let fixture = Fixture::new(&format!("{REMOTE}\n{LOCAL_INSTALL}"));
    let installed = fixture.project.join("cargo-install/bin/app");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::write(&installed, "old binary").unwrap();
    let output = fixture
        .command()
        .env("FAIL_CARGO_INSTALL", "1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("controlled cargo installation failure")
    );
    assert!(fixture.installed("dest1", "app").exists());
    assert!(fixture.installed("dest2", "app").exists());
    assert_eq!(fs::read_to_string(installed).unwrap(), "old binary");
}

#[test]
fn remote_failure_does_not_cancel_local_cargo_install() {
    let fixture = Fixture::new(&format!("{REMOTE}\n{LOCAL_INSTALL}"));
    let output = fixture
        .command()
        .env("FAIL_BUILD", "builder1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(fixture.project.join("cargo-install/bin/app").exists());
    assert!(!fixture.installed("dest1", "app").exists());
}

#[test]
fn local_install_supports_listing_check_and_cleanup() {
    let fixture = Fixture::new(LOCAL_INSTALL);
    for arguments in [
        vec!["list"],
        vec!["--list-hosts"],
        vec!["--list-builders"],
        vec!["--check"],
    ] {
        let output = fixture.output(&arguments);
        assert_ok(&output);
        assert!(String::from_utf8_lossy(&output.stdout).contains("local"));
    }
    assert!(!fixture.project.join("cargo-install").exists());
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
    assert_ok(&fixture.output(&[]));
    let cache = fixture.project.join("target/cache-marker");
    assert!(cache.exists());
    assert_ok(&fixture.output(&["clean", "--host", "local", "--dry-run"]));
    assert!(cache.exists());
    assert_ok(&fixture.output(&["clean", "--host", "local"]));
    assert!(!cache.exists());
    assert!(fixture.project.join("cargo-install/bin/app").exists());
}

#[test]
fn real_local_cargo_install_tracks_selected_workspace_package() {
    let fixture = Fixture::new(LOCAL_INSTALL);
    let manifest =
        fs::read_to_string(fixture.project.join("Cargo.toml")).unwrap();
    let member = fixture.project.join("member");
    fs::create_dir_all(member.join("src")).unwrap();
    fs::write(member.join("Cargo.toml"), manifest).unwrap();
    fs::write(member.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        fixture.project.join("Cargo.toml"),
        "[workspace]\nmembers=['member']\nresolver='3'\n",
    )
    .unwrap();
    for selector in [
        vec!["--package", "app"],
        vec!["--manifest-path", "member/Cargo.toml"],
    ] {
        let output = fixture
            .command()
            .env("CARGO", env!("CARGO"))
            .args([
                "--unlocked",
                "--profile",
                "dev",
                "--features",
                "extra",
                "--bin",
                "gated",
            ])
            .args(selector)
            .output()
            .unwrap();
        assert_ok(&output);
    }
    let root = fixture.project.join("cargo-install");
    assert!(
        Command::new(root.join("bin/gated"))
            .status()
            .unwrap()
            .success()
    );
    assert!(!root.join("bin/app").exists());
    let listing = Command::new(env!("CARGO"))
        .args(["install", "--list", "--root"])
        .arg(&root)
        .output()
        .unwrap();
    assert_ok(&listing);
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains("app v0.1.0"));
    assert!(text.contains("gated"));
    assert!(root.join(".crates2.json").exists());
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
}

#[test]
fn virtual_workspace_requires_selection_and_member_manifest_selects_member() {
    let fixture = Fixture::new(REMOTE);
    let package =
        fs::read_to_string(fixture.project.join("Cargo.toml")).unwrap();
    for name in ["first", "second"] {
        let directory = fixture.project.join(name);
        fs::create_dir_all(directory.join("src")).unwrap();
        fs::write(directory.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(
            directory.join("Cargo.toml"),
            package.replace("name='app'", &format!("name='{name}'")),
        )
        .unwrap();
    }
    fs::write(
        fixture.project.join("Cargo.toml"),
        "[workspace]\nmembers=['first','second']\nresolver='3'",
    )
    .unwrap();
    let output = fixture.output(&["--dry-run"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("ambiguous virtual workspace")
    );
    assert_ok(&fixture.output(&["--dry-run", "-p", "first@0.1.0"]));
    let output =
        fixture.output(&["--dry-run", "--manifest-path", "second/Cargo.toml"]);
    assert_ok(&output);
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Package: second")
    );
}

#[test]
fn synchronization_and_retrieval_failures_skip_installations_but_allow_retry() {
    let fixture = Fixture::new(REMOTE);
    for fault in ["FAIL_SYNC", "FAIL_RETRIEVE"] {
        let output = fixture.command().env(fault, "1").output().unwrap();
        assert!(!output.status.success());
        assert!(!fixture.installed("dest1", "app").exists());
    }
    assert_ok(&fixture.output(&[]));
}

#[test]
fn local_failure_before_synchronization_releases_remote_lock() {
    let fixture = Fixture::new(REMOTE);
    let unsupported = fixture.project.join("new\nline.txt");
    fs::write(&unsupported, "").unwrap();
    let output = fixture.output(&[]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("newline"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fixture.events("rsync"), Vec::<Value>::new());
    fs::remove_file(unsupported).unwrap();
    assert_ok(&fixture.output(&[]));
}

#[test]
fn lost_build_session_does_not_leave_a_permanent_lock() {
    let fixture = Fixture::new(REMOTE);
    let output = fixture
        .command()
        .env("LOSE_BUILD", "builder1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!fixture.installed("dest1", "app").exists());
    assert_ok(&fixture.output(&[]));
    assert!(fixture.installed("dest1", "app").exists());
}

#[test]
fn tracked_required_inputs_override_ignore_rules_but_secrets_do_not() {
    let fixture = Fixture::new(REMOTE);
    assert!(
        Command::new("git")
            .args(["-c", "init.templateDir=", "init", "--quiet"])
            .arg(&fixture.project)
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        fixture.project.join(".gitignore"),
        "src/main.rs\nignored.txt\n",
    )
    .unwrap();
    fs::write(fixture.project.join(".env"), "tracked secret").unwrap();
    fs::write(fixture.project.join("ignored.txt"), "ignored").unwrap();
    assert!(
        Command::new("git")
            .current_dir(&fixture.project)
            .args(["add", "-f", "src/main.rs", ".env"])
            .status()
            .unwrap()
            .success()
    );
    assert_ok(&fixture.output(&[]));
    let cache = fixture.remotes.join("builder1/cache space ' $;meta");
    let source = fs::read_dir(cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("source");
    assert!(source.join("src/main.rs").exists());
    for excluded in [".git", ".env", "ignored.txt"] {
        assert!(!source.join(excluded).exists());
    }
}

#[test]
fn ignored_lockfile_syncs_only_at_the_workspace_root() {
    let fixture = Fixture::new(REMOTE);
    fs::write(fixture.project.join(".gitignore"), "Cargo.lock\n").unwrap();
    fs::write(fixture.project.join("Cargo.lock"), "version = 4\n").unwrap();
    fs::write(fixture.project.join("src/Cargo.lock"), "ignored").unwrap();

    assert_ok(&fixture.output(&[]));
    let source = remote_workspace(&fixture, "builder1").join("source");
    assert_eq!(
        fs::read_to_string(source.join("Cargo.lock")).unwrap(),
        "version = 4\n"
    );
    assert!(!source.join("src/Cargo.lock").exists());
}

#[test]
fn ignored_required_inputs_and_external_symlinks_fail_before_sync() {
    let fixture = Fixture::new(REMOTE);
    fs::write(fixture.project.join(".gitignore"), "src/main.rs\n").unwrap();
    let output = fixture.output(&["--dry-run"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("required build input")
    );
    fs::remove_file(fixture.project.join(".gitignore")).unwrap();
    std::os::unix::fs::symlink(
        &fixture.config,
        fixture.project.join("external-link"),
    )
    .unwrap();
    let output = fixture.output(&["--dry-run"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("source symlink"));
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
}

#[test]
fn real_compiler_failure_reports_readable_diagnostics_without_installation() {
    let fixture = Fixture::new(
        "[builders.local]\nhost='local'\n[hosts.here]\nbuilder='local'\nhost='local'\ninstall-dir='installed'",
    );
    fs::write(
        fixture.project.join("src/main.rs"),
        "fn main() { let x: u8 = \"wrong\"; }\n",
    )
    .unwrap();
    let output = fixture
        .command()
        .env("CARGO", env!("CARGO"))
        .args(["--unlocked", "--profile", "dev"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("mismatched types"), "{text}");
    assert!(!text.contains("\"reason\":\"compiler-message\""));
    assert!(!fixture.project.join("installed").exists());
}

#[test]
fn add_alias_creates_config_without_a_project_and_uses_ssh_defaults() {
    let fixture = Fixture::new("");
    fs::remove_file(&fixture.config).unwrap();
    let output = fixture
        .command()
        .current_dir(&fixture.root)
        .args(["add", "builder1"])
        .env("MOCK_ARCH", "aarch64")
        .env("MOCK_RUST_TARGET", "aarch64-unknown-linux-musl")
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("Linux aarch64"));
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    assert_eq!(
        config["hosts"]["builder1"]["builder"].as_str(),
        Some("builder1")
    );
    assert_eq!(
        config["builders"]["builder1"]["target"].as_str(),
        Some("aarch64-unknown-linux-musl")
    );
    assert!(config["hosts"]["builder1"].get("identity-file").is_none());
    let calls = fixture.events("ssh");
    assert_eq!(calls.len(), 1);
    let args = calls[0]["args"].as_array().unwrap();
    assert!(args.contains(&Value::String("builder1".into())));
    assert!(!args.contains(&Value::String("-i".into())));
    assert!(
        fixture
            .events("cargo")
            .iter()
            .all(|event| event["args"][0] == "--version")
    );
}

#[test]
fn add_explicit_identity_survives_every_deployment_phase_and_check() {
    let fixture = Fixture::new("");
    let identity = fixture.root.join("identity ' space $;key");
    fs::write(&identity, "test-only key placeholder").unwrap();
    let output = fixture
        .command()
        .args([
            "add",
            "alice@builder1",
            "--name",
            "staging",
            "--identity-file",
        ])
        .arg(&identity)
        .env("REQUIRE_IDENTITY", &identity)
        .output()
        .unwrap();
    assert_ok(&output);
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    for section in ["hosts", "builders"] {
        assert_eq!(
            config[section]["staging"]["identity-file"].as_str(),
            identity.to_str()
        );
    }
    assert_ok(
        &fixture
            .command()
            .args(["--host", "staging"])
            .env("REQUIRE_IDENTITY", &identity)
            .output()
            .unwrap(),
    );
    assert_ok(
        &fixture
            .command()
            .args(["--check", "--host", "staging"])
            .env("REQUIRE_IDENTITY", &identity)
            .output()
            .unwrap(),
    );
    assert!(
        fixture
            .remotes
            .join("alice@builder1/.local/bin/app")
            .exists()
    );
    assert_eq!(fixture.retrievals(), 1);
}

#[test]
fn add_to_existing_builder_preserves_comments_and_does_not_infer_compatibility()
{
    let original = format!("# keep my configuration comments\n{REMOTE}");
    let fixture = Fixture::new(&original);
    let output = fixture
        .command()
        .args(["add", "m4", "--builder", "one"])
        .env("MOCK_OS", "Darwin")
        .env("MOCK_ARCH", "arm64")
        .env("MOCK_RUST_TARGET", "none")
        .env("MOCK_NO_CARGO", "1")
        .output()
        .unwrap();
    assert_ok(&output);
    let text = fs::read_to_string(&fixture.config).unwrap();
    assert!(text.contains("# keep my configuration comments"));
    let config: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(config["builders"].as_table().unwrap().len(), 1);
    assert_eq!(config["hosts"]["m4"]["builder"].as_str(), Some("one"));
    assert_eq!(config["groups"]["both"].as_array().unwrap().len(), 2);
}

#[test]
fn add_without_rust_keeps_target_native_and_reports_missing_prerequisites() {
    let fixture = Fixture::new("");
    let output = fixture
        .command()
        .args(["add", "pi5"])
        .env("MOCK_RUST_TARGET", "none")
        .env("MOCK_NO_CARGO", "1")
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("prerequisite missing")
    );
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    assert!(config["builders"]["pi5"].get("target").is_none());
}

#[test]
fn add_failures_never_replace_config_or_contact_hosts_for_invalid_input() {
    let fixture = Fixture::new(REMOTE);
    for arguments in [
        vec!["add"],
        vec!["add", "good", "bad;host"],
        vec!["add", "one", "two", "--name", "shared"],
        vec!["add", "good", "local"],
        vec!["add", "good", "--identity-file", "missing-key"],
        vec!["add", "one"],
        vec!["add", "host", "--force", "--builder", "missing"],
        vec!["add", "host", "--builder", "missing"],
        vec!["--dry-run", "add", "host"],
    ] {
        let output = fixture.output(&arguments);
        assert!(!output.status.success());
        assert_eq!(fs::read_to_string(&fixture.config).unwrap(), REMOTE);
    }
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
    let output = fixture
        .command()
        .args(["add", "unreachable"])
        .env("FAIL_SSH", "unreachable")
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("SKIP"));
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("controlled SSH failure")
    );
    assert_eq!(fs::read_to_string(&fixture.config).unwrap(), REMOTE);
    let output = fixture
        .command()
        .args(["add", "windows"])
        .env("MOCK_OS", "Windows")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read_to_string(&fixture.config).unwrap(), REMOTE);
    fs::write(&fixture.config, "[malformed").unwrap();
    let count = fixture.events("ssh").len();
    assert!(!fixture.output(&["add", "builder1"]).status.success());
    assert_eq!(fixture.events("ssh").len(), count);
    assert_eq!(fs::read_to_string(&fixture.config).unwrap(), "[malformed");
}

#[test]
fn add_respects_config_after_subcommand_and_failed_connect_creates_nothing() {
    let fixture = Fixture::new("");
    let new_config = fixture.root.join("new configuration/config.toml");
    let output = fixture
        .command()
        .args(["add", "unreachable", "--config"])
        .arg(&new_config)
        .env("FAIL_SSH", "unreachable")
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(String::from_utf8_lossy(&output.stdout).contains("SKIP"));
    assert!(!new_config.parent().unwrap().exists());
    let output = fixture
        .command()
        .args(["add", "builder1", "--config"])
        .arg(&new_config)
        .output()
        .unwrap();
    assert_ok(&output);
    assert!(new_config.exists());
}

#[test]
fn add_skips_existing_destinations_without_connecting_or_writing() {
    let fixture = Fixture::new(REMOTE);
    for arguments in [
        vec!["add", "a", "b", "a"],
        vec!["add", "different-host", "--name", "a"],
    ] {
        let output = fixture.output(&arguments);
        assert_ok(&output);
        let warning = String::from_utf8_lossy(&output.stderr);
        assert!(warning.contains("already exists; skipping"), "{warning}");
        assert!(warning.contains("--force"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("ADDED"));
        assert_eq!(fs::read_to_string(&fixture.config).unwrap(), REMOTE);
    }
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
    assert!(!fixture.config.with_extension("toml.lock").exists());

    let output = fixture.output(&["add", "mini", "a", "hydra"]);
    assert_ok(&output);
    assert_eq!(fixture.events("ssh").len(), 2);
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    let original: toml::Value = toml::from_str(REMOTE).unwrap();
    for host in ["a", "b"] {
        assert_eq!(config["hosts"][host], original["hosts"][host]);
    }
    for host in ["mini", "hydra"] {
        assert_eq!(config["hosts"][host]["host"].as_str(), Some(host));
    }
}

#[test]
fn add_force_replaces_native_entries_and_preserves_unrelated_settings() {
    let original = format!(
        "# keep this comment\n{REMOTE}\n[hosts.one]\nhost='old'\nbuilder='one'\ninstall-dir='~/custom'\n"
    );
    let fixture = Fixture::new(&original);
    let output = fixture
        .command()
        .args(["add", "new-host", "--name", "one", "--force"])
        .env("MOCK_RUST_TARGET", "x86_64-unknown-linux-gnu")
        .output()
        .unwrap();
    assert_ok(&output);
    let text = fs::read_to_string(&fixture.config).unwrap();
    assert!(text.contains("# keep this comment"));
    let config: toml::Value = toml::from_str(&text).unwrap();
    let original: toml::Value = toml::from_str(&original).unwrap();
    for section in ["hosts", "builders"] {
        assert_eq!(config[section]["one"]["host"].as_str(), Some("new-host"));
    }
    assert!(config["hosts"]["one"].get("install-dir").is_none());
    assert!(config["builders"]["one"].get("build-dir").is_none());
    assert_eq!(
        config["builders"]["one"]["target"].as_str(),
        Some("x86_64-unknown-linux-gnu")
    );
    for host in ["a", "b"] {
        assert_eq!(config["hosts"][host], original["hosts"][host]);
    }
    assert_eq!(config["groups"], original["groups"]);
    assert_eq!(fixture.events("ssh").len(), 1);
}

#[test]
fn add_force_with_explicit_builder_preserves_builders_and_deduplicates() {
    let fixture = Fixture::new(REMOTE);
    assert_ok(&fixture.output(&[
        "add",
        "a",
        "a",
        "mini",
        "--force",
        "--builder",
        "one",
    ]));
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    let original: toml::Value = toml::from_str(REMOTE).unwrap();
    assert_eq!(config["builders"], original["builders"]);
    assert_eq!(config["hosts"]["b"], original["hosts"]["b"]);
    assert_eq!(config["groups"], original["groups"]);
    for host in ["a", "mini"] {
        assert_eq!(config["hosts"][host]["host"].as_str(), Some(host));
        assert_eq!(config["hosts"][host]["builder"].as_str(), Some("one"));
        assert!(config["hosts"][host].get("install-dir").is_none());
    }
    assert_eq!(fixture.events("ssh").len(), 2);
}

#[test]
fn add_force_preserves_existing_entries_when_probing_fails() {
    let fixture = Fixture::new(REMOTE);
    for (variable, succeeds) in [("FAIL_SSH", true), ("FAIL_PROBE", false)] {
        let output = fixture
            .command()
            .args(["add", "a", "--force"])
            .env(variable, "a")
            .output()
            .unwrap();
        assert_eq!(output.status.success(), succeeds);
        assert_eq!(fs::read_to_string(&fixture.config).unwrap(), REMOTE);
    }
}

#[test]
fn add_force_handles_builder_collisions_but_protects_implicit_local() {
    let fixture = Fixture::new(REMOTE);
    assert_ok(&fixture.output(&["add", "one", "--force"]));
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    assert_eq!(config["builders"]["one"]["host"].as_str(), Some("one"));
    assert_eq!(config["hosts"]["one"]["builder"].as_str(), Some("one"));

    let local = "[local]\nenabled=true\n";
    fs::write(&fixture.config, local).unwrap();
    let calls = fixture.events("ssh").len();
    for arguments in [
        vec!["add", "remote", "--name", "local", "--force"],
        vec!["add", "remote", "--builder", "local", "--force"],
    ] {
        assert!(!fixture.output(&arguments).status.success());
        assert_eq!(fs::read_to_string(&fixture.config).unwrap(), local);
    }
    assert_eq!(fixture.events("ssh").len(), calls);
}

#[test]
fn add_batch_skips_unreachable_and_repeated_hosts() {
    let fixture = Fixture::new("");
    let output = fixture
        .command()
        .args(["add", "mini", "cthulhu", "hydra", "cthulhu"])
        .env("FAIL_SSH", "cthulhu")
        .output()
        .unwrap();
    assert_ok(&output);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("SSH connection failed"));
    assert!(text.contains("Repeated host"));
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    for section in ["hosts", "builders"] {
        assert_eq!(config[section].as_table().unwrap().len(), 2);
        for host in ["mini", "hydra"] {
            assert_eq!(config[section][host]["host"].as_str(), Some(host));
        }
    }
    assert_eq!(fixture.events("ssh").len(), 3);
}

#[test]
fn add_batch_applies_shared_options_and_deduplicates_successes() {
    let fixture = Fixture::new(REMOTE);
    let identity = fixture.root.join("shared key ' $;");
    fs::write(&identity, "test key").unwrap();
    let output = fixture
        .command()
        .args(["add", "mini", "hydra", "mini", "--builder", "one", "-i"])
        .arg(&identity)
        .env("REQUIRE_IDENTITY", &identity)
        .output()
        .unwrap();
    assert_ok(&output);
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    assert_eq!(config["builders"].as_table().unwrap().len(), 1);
    for host in ["mini", "hydra"] {
        assert_eq!(config["hosts"][host]["builder"].as_str(), Some("one"));
        assert_eq!(
            config["hosts"][host]["identity-file"].as_str(),
            identity.to_str()
        );
    }
    assert_eq!(fixture.events("ssh").len(), 2);
}

#[test]
fn add_remote_probe_errors_are_not_connection_skips() {
    let fixture = Fixture::new("");
    let output = fixture
        .command()
        .args(["add", "broken"])
        .env("FAIL_PROBE", "broken")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("controlled probe failure")
    );
    assert_eq!(fs::read_to_string(&fixture.config).unwrap(), "");
}

#[test]
fn add_local_creates_config_and_detects_native_toolchain_without_a_project() {
    let fixture = Fixture::new("");
    let new_config = fixture.root.join("new local/config.toml");
    let output = fixture
        .command()
        .current_dir(&fixture.root)
        .args(["add-local", "--config"])
        .arg(&new_config)
        .env("MOCK_LOCAL_PROBE", "1")
        .env("MOCK_OS", "Darwin")
        .env("MOCK_ARCH", "arm64")
        .env("MOCK_RUST_TARGET", "aarch64-apple-darwin")
        .output()
        .unwrap();
    assert_ok(&output);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Darwin arm64"));
    assert!(text.contains("aarch64-apple-darwin"));
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&new_config).unwrap()).unwrap();
    assert_eq!(config["local"]["enabled"].as_bool(), Some(true));
    assert!(config["local"].get("root").is_none());
    assert!(config.get("builders").is_none());
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
    assert!(
        fixture
            .events("cargo")
            .iter()
            .all(|e| e["args"][0] == "--version")
    );
    let listing = fixture
        .command()
        .args(["list", "--config"])
        .arg(&new_config)
        .output()
        .unwrap();
    assert_ok(&listing);
    assert!(String::from_utf8_lossy(&listing.stdout).contains("~/.cargo/bin"));
}

#[test]
fn add_local_preserves_configuration_and_can_reenable_or_override_root() {
    let original = format!(
        "# keep this\nlocal = {{ enabled = false, root = '~/apps' }} # local comment\n{REMOTE}"
    );
    let fixture = Fixture::new(&original);
    assert_ok(&fixture.output(&["add-local"]));
    let first = fs::read_to_string(&fixture.config).unwrap();
    assert!(first.contains("# keep this"));
    assert!(first.contains("# local comment"));
    let config: toml::Value = toml::from_str(&first).unwrap();
    assert_eq!(config["local"]["enabled"].as_bool(), Some(true));
    assert_eq!(config["local"]["root"].as_str(), Some("~/apps"));
    assert_eq!(config["hosts"].as_table().unwrap().len(), 2);
    assert_eq!(config["groups"]["both"].as_array().unwrap().len(), 2);
    assert_ok(&fixture.output(&["add-local"]));
    assert_eq!(fs::read_to_string(&fixture.config).unwrap(), first);
    let root = fixture.root.join("cargo root ' $;meta");
    assert_ok(
        &fixture
            .command()
            .args(["add-local", "--root"])
            .arg(&root)
            .output()
            .unwrap(),
    );
    let config: toml::Value =
        toml::from_str(&fs::read_to_string(&fixture.config).unwrap()).unwrap();
    assert_eq!(config["local"]["root"].as_str(), root.to_str());
    assert!(!root.exists());
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
}

#[test]
fn add_local_warns_about_missing_toolchain_and_honors_cargo() {
    let fixture = Fixture::new("");
    let output = fixture
        .command()
        .arg("add-local")
        .env("MOCK_LOCAL_PROBE", "1")
        .env("MOCK_RUST_TARGET", "none")
        .env("CARGO", fixture.tools.join("missing-cargo"))
        .output()
        .unwrap();
    assert_ok(&output);
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(text.contains("missing-cargo"));
    assert!(text.contains("prerequisite missing"));
    assert_eq!(fixture.events("cargo"), Vec::<Value>::new());
    assert!(
        fs::read_to_string(&fixture.config)
            .unwrap()
            .contains("enabled = true")
    );
}

#[test]
fn add_local_rejects_invalid_roots_and_name_conflicts_without_changes() {
    for original in [
        "[malformed",
        "[builders.local]\nhost='remote'",
        "[builders.other]\nhost='remote'\n[hosts.local]\nbuilder='other'",
    ] {
        let fixture = Fixture::new(original);
        assert!(!fixture.output(&["add-local"]).status.success());
        assert_eq!(fs::read_to_string(&fixture.config).unwrap(), original);
        assert_eq!(fixture.events("uname"), Vec::<Value>::new());
    }
    let fixture = Fixture::new("");
    for args in [
        vec!["add-local", "--root", ""],
        vec!["add-local", "--root", "~someone/path"],
        vec!["--dry-run", "add-local"],
    ] {
        assert!(!fixture.output(&args).status.success());
        assert_eq!(fs::read_to_string(&fixture.config).unwrap(), "");
    }
    assert_eq!(fixture.events("uname"), Vec::<Value>::new());
}

#[test]
fn list_shows_destinations_builders_targets_directories_and_groups_offline() {
    let fixture = Fixture::new(&format!(
        "{REMOTE}\n[builders.native]\nhost='local'\ntarget='aarch64-apple-darwin'\n[hosts.here]\nbuilder='native'\nhost='local'\ninstall-dir='/custom/bin'"
    ));
    let output = fixture
        .command()
        .current_dir(&fixture.root)
        .env_remove("NO_COLOR")
        .args(["list"])
        .output()
        .unwrap();
    assert_ok(&output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Deployment targets (3)"));
    for expected in [
        "SSH HOST",
        "BUILDER",
        "RUST TARGET",
        "INSTALL DIR",
        "dest1",
        "dest2",
        "native",
        "local",
        "aarch64-apple-darwin",
        "/custom/bin",
        "~/bin space ' $;meta",
        "Groups",
        "both",
        "a, b",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(text.is_ascii());
    assert!(!text.contains('\x1b'));
    for tool in ["cargo", "ssh", "rsync", "scp"] {
        assert_eq!(fixture.events(tool), Vec::<Value>::new());
    }
    assert_eq!(fs::read_dir(&fixture.remotes).unwrap().count(), 0);
}

#[test]
fn list_handles_an_empty_config_and_rejects_malformed_config() {
    let fixture = Fixture::new("");
    let output = fixture.output(&["list"]);
    assert_ok(&output);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("No targets configured"));
    assert!(text.contains("cargo deploy add"));
    fs::write(&fixture.config, "[hosts.bad]\nbuilder='missing'").unwrap();
    let output = fixture.output(&["list"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown builder")
    );
    assert_eq!(fixture.events("ssh"), Vec::<Value>::new());
}

#[test]
fn listing_missing_or_empty_config_succeeds_with_registration_hint() {
    let fixture = Fixture::new("");
    for missing in [false, true] {
        if missing {
            fs::remove_file(&fixture.config).unwrap();
        }
        for args in [
            vec!["list"],
            vec!["--list-hosts"],
            vec!["--list-builders"],
            vec!["--list-hosts", "--list-builders"],
        ] {
            let output = fixture
                .command()
                .current_dir(&fixture.root)
                .env_remove("NO_COLOR")
                .args(args)
                .output()
                .unwrap();
            assert_ok(&output);
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(text.contains("No targets configured."));
            assert!(text.contains("cargo deploy add <SSH-HOST>..."));
            assert!(!text.contains('\x1b'));
            assert_eq!(output.stderr, Vec::<u8>::new());
        }
        assert!(
            !fixture
                .output(&["--list-hosts", "--host", "unknown"])
                .status
                .success()
        );
    }
    assert!(!fixture.config.exists());
    assert_eq!(fs::read_to_string(&fixture.log).unwrap(), "");
    assert!(!fixture.output(&["--dry-run"]).status.success());
}

#[test]
fn listing_missing_default_config_succeeds_without_creating_it() {
    let temporary = tempfile::tempdir().unwrap();
    for xdg in [Some("xdg"), None] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cargo-deploy"));
        command.arg("list").env("HOME", temporary.path());
        if let Some(xdg) = xdg {
            command.env("XDG_CONFIG_HOME", temporary.path().join(xdg));
        } else {
            command.env_remove("XDG_CONFIG_HOME");
        }
        let output = command.output().unwrap();
        assert_ok(&output);
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains("cargo deploy add <SSH-HOST>...")
        );
        assert_eq!(output.stderr, Vec::<u8>::new());
    }
    assert_eq!(fs::read_dir(temporary.path()).unwrap().count(), 0);
}

#[test]
fn listing_rejects_invalid_and_unreadable_configuration() {
    let fixture = Fixture::new("[invalid toml");
    for args in ["list", "--list-hosts", "--list-builders"] {
        let output = fixture.output(&[args]);
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("parse configuration")
        );
    }
    fs::remove_file(&fixture.config).unwrap();
    // A directory produces a read error even when tests run as root.
    fs::create_dir(&fixture.config).unwrap();
    for args in ["list", "--list-hosts", "--list-builders"] {
        let output = fixture.output(&[args]);
        assert!(!output.status.success());
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(text.contains("read configuration"));
        assert!(text.contains(fixture.config.to_str().unwrap()));
        assert_eq!(output.stdout, Vec::<u8>::new());
    }
    assert_eq!(fs::read_to_string(&fixture.log).unwrap(), "");
}

#[test]
fn empty_listing_notice_is_yellow_only_when_color_is_enabled() {
    let fixture = Fixture::new("");
    for missing in [false, true] {
        if missing {
            fs::remove_file(&fixture.config).unwrap();
        }
        for (term, no_color) in [
            ("xterm-256color", false),
            ("xterm-256color", true),
            ("dumb", false),
        ] {
            let mut command = fixture.pty_command(&["list"]);
            command.env("TERM", term);
            if no_color {
                command.env("NO_COLOR", "");
            }
            let output = command.output().unwrap();
            assert_ok(&output);
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(text.contains("No targets configured."));
            assert!(text.contains("cargo deploy add <SSH-HOST>..."));
            let colored = term != "dumb" && !no_color;
            assert_eq!(
                text.contains("\x1b[33mNo targets configured."),
                colored
            );
            assert_eq!(text.contains('\x1b'), colored);
        }
    }
}

#[test]
fn list_terminal_output_respects_color_and_terminal_capabilities() {
    let fixture = Fixture::new(REMOTE);
    for (term, no_color) in [
        ("xterm-256color", false),
        ("xterm-256color", true),
        ("dumb", false),
    ] {
        let mut command = Command::new("python3");
        command
            .args([
                "-c",
                include_str!("fixtures/terminal.py"),
                env!("CARGO_BIN_EXE_cargo-deploy"),
                "list",
                "--config",
            ])
            .arg(&fixture.config)
            .current_dir(&fixture.root)
            .env("TERM", term)
            .env_remove("NO_COLOR");
        if no_color {
            command.env("NO_COLOR", "");
        }
        let output = command.output().unwrap();
        assert_ok(&output);
        let text = String::from_utf8(output.stdout).unwrap();
        if term == "dumb" {
            assert!(text.is_ascii());
            assert!(!text.contains('\x1b'));
        } else {
            assert!(text.contains("▸ Deployment targets"));
            assert!(text.contains('│'));
            assert!(text.contains('─'));
            assert_eq!(text.contains('\x1b'), !no_color);
        }
    }
}

#[test]
fn tty_deploy_renders_live_per_target_progress_and_cargo_compile_counts() {
    let fixture = Fixture::new(REMOTE);
    let ready_path = fixture.root.join("builder1-ready");
    let release_path = fixture.root.join("builder1-release");
    assert!(
        Command::new("mkfifo")
            .arg(&ready_path)
            .arg(&release_path)
            .status()
            .unwrap()
            .success()
    );
    let mut ready = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&ready_path)
        .unwrap();
    let mut release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release_path)
        .unwrap();

    let mut child = fixture
        .pty_command(&[])
        .env("MOCK_CARGO_PROGRESS", "1")
        .env("MOCK_BARRIER", &fixture.root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut all = Vec::new();
        let mut buf = [0u8; 4096];
        let mut notified = false;
        while let Ok(count) = stdout.read(&mut buf) {
            if count == 0 {
                break;
            }
            all.extend_from_slice(&buf[..count]);
            if !notified {
                let text = String::from_utf8_lossy(&all);
                if text.contains("2/5") && text.contains("dep, app(bin)") {
                    let _ = tx.send(());
                    notified = true;
                }
            }
        }
        all
    });

    let mut byte = [0u8; 1];
    ready.read_exact(&mut byte).unwrap();
    let saw_live_progress = rx.recv_timeout(Duration::from_secs(10)).is_ok();
    release.write_all(b"G").unwrap();
    let status = child.wait().unwrap();
    let captured = String::from_utf8(reader.join().unwrap()).unwrap();

    assert!(status.success(), "{captured}");
    assert!(
        saw_live_progress,
        "did not observe live Cargo progress mid-build:\n{captured:?}"
    );
    // Live mode redraws the two destination rows in place through each stage.
    assert!(captured.contains("\x1b[2A"), "{captured:?}");
    assert!(captured.contains("\x1b[K"), "{captured:?}");
    assert!(captured.contains("\x1b[1;36m"), "{captured:?}");
    assert!(captured.contains("Syncing"), "{captured:?}");
    assert!(captured.contains("Building"), "{captured:?}");
    assert!(captured.contains("2/5"), "{captured:?}");
    assert!(captured.contains("dep, app(bin)"), "{captured:?}");
    assert!(captured.contains("Retrieving"), "{captured:?}");
    assert!(captured.contains("Installing"), "{captured:?}");
    assert!(
        captured.contains("\x1b[1;32m✓ Deployed\x1b[0m"),
        "{captured:?}"
    );
    assert!(fixture.installed("dest1", "app").exists());
    assert!(fixture.installed("dest2", "app").exists());
}

#[test]
fn tty_deploy_respects_no_color_dumb_term_verbose_and_pipes() {
    let fixture = Fixture::new(REMOTE);

    // Real TTY with NO_COLOR: keeps live cursor redraws and symbols, no SGR color.
    let no_color = fixture
        .pty_command(&[])
        .env("NO_COLOR", "1")
        .env("MOCK_CARGO_PROGRESS", "1")
        .output()
        .unwrap();
    assert_ok(&no_color);
    let text = String::from_utf8(no_color.stdout).unwrap();
    assert!(text.contains("\x1b[2A"), "{text:?}");
    assert!(text.contains("✓ Deployed"), "{text:?}");
    assert!(!text.contains("\x1b[1;32m"), "{text:?}");
    assert!(!text.contains("\x1b[32m"), "{text:?}");

    // TERM=dumb in a TTY: plain ASCII line-oriented output without escapes.
    let dumb = fixture
        .pty_command(&[])
        .env("TERM", "dumb")
        .output()
        .unwrap();
    assert_ok(&dumb);
    let text = String::from_utf8(dumb.stdout).unwrap();
    assert!(text.is_ascii(), "{text:?}");
    assert!(!text.contains('\x1b'), "{text:?}");
    assert!(text.contains("BUILD "), "{text:?}");
    assert!(text.contains("OK "), "{text:?}");

    // --verbose in a TTY: line-oriented colored output so commands stream cleanly.
    let verbose = fixture.pty_command(&["--verbose"]).output().unwrap();
    assert_ok(&verbose);
    let text = String::from_utf8(verbose.stdout).unwrap();
    assert!(!text.contains("\x1b[2A"), "{text:?}");
    assert!(text.contains("RUN "), "{text:?}");
    assert!(text.contains("✓ OK"), "{text:?}");

    // Non-TTY (piped stdout): plain ASCII line-oriented output, no escapes.
    let piped = fixture.command().env_remove("NO_COLOR").output().unwrap();
    assert_ok(&piped);
    let text = String::from_utf8(piped.stdout).unwrap();
    assert!(text.is_ascii(), "{text:?}");
    assert!(!text.contains('\x1b'), "{text:?}");
    assert!(text.contains("BUILD "), "{text:?}");
    assert!(text.contains("WAIT "), "{text:?}");
    assert!(text.contains("OK "), "{text:?}");
}

#[test]
fn tty_deploy_with_real_cargo_tracks_multi_crate_progress_and_failures() {
    let fixture = Fixture::new(
        "[builders.local]\nhost='local'\n[hosts.here]\nbuilder='local'\nhost='local'\ninstall-dir='installed'",
    );
    let dep = fixture.project.join("dep");
    fs::create_dir_all(dep.join("src")).unwrap();
    fs::write(
        dep.join("Cargo.toml"),
        "[package]\nname='dep'\nversion='0.1.0'\nedition='2024'\n",
    )
    .unwrap();
    fs::write(dep.join("src/lib.rs"), "pub fn value() -> u32 { 42 }\n")
        .unwrap();
    let mut manifest = fs::OpenOptions::new()
        .append(true)
        .open(fixture.project.join("Cargo.toml"))
        .unwrap();
    writeln!(manifest, "[dependencies]\ndep = {{ path = 'dep' }}").unwrap();
    fs::write(
        fixture.project.join("src/main.rs"),
        "fn main() { let _ = dep::value(); }\n",
    )
    .unwrap();

    let output = fixture
        .pty_command(&["--unlocked", "--profile", "dev"])
        .env("CARGO", env!("CARGO"))
        .output()
        .unwrap();
    assert_ok(&output);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("\x1b[1A"), "{text:?}");
    assert!(text.contains("/2"), "{text:?}");
    assert!(text.contains("✓ Deployed"), "{text:?}");
    assert!(fixture.project.join("installed/app").exists());

    // Now break compilation and verify clean Skipped row + retained diagnostics.
    fs::write(
        fixture.project.join("src/main.rs"),
        "fn main() { let x: u8 = \"wrong\"; }\n",
    )
    .unwrap();
    let failed = fixture
        .pty_command(&["--unlocked", "--profile", "dev"])
        .env("CARGO", env!("CARGO"))
        .output()
        .unwrap();
    assert!(!failed.status.success());
    let text = String::from_utf8(failed.stdout).unwrap();
    assert!(text.contains("↷ Skipped"), "{text:?}");
    assert!(text.contains("mismatched types"), "{text:?}");
    let (_, after_fail) =
        text.split_once("✗ FAIL").expect("missing FAIL block");
    assert!(
        !after_fail.contains("Building ["),
        "raw progress bar leaked into failure diagnostics:\n{after_fail}"
    );
}

#[test]
fn tty_deploy_reports_partial_failures_and_deferred_warnings() {
    let fixture = Fixture::new(&format!(
        "{REMOTE}\n[builders.two]\nhost='builder2'\n[hosts.c]\nbuilder='two'\nhost='dest3'\n"
    ));
    let output = fixture
        .pty_command(&[])
        .env("FAIL_BUILD", "builder2")
        .env("FAIL_INSTALL", "dest1")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("✓ Deployed"), "{text:?}");
    assert!(text.contains("✗ Failed"), "{text:?}");
    assert!(text.contains("↷ Skipped"), "{text:?}");
    assert!(text.contains("controlled compiler diagnostic"), "{text:?}");
    assert!(text.contains("controlled destination failure"), "{text:?}");
    assert!(
        text.contains("1 successful, 1 failed, 1 skipped"),
        "{text:?}"
    );

    // A lost build connection is reported cleanly after the live frame.
    let lost = fixture
        .pty_command(&[])
        .env("LOSE_BUILD", "builder1")
        .output()
        .unwrap();
    assert!(!lost.status.success());
    let text = String::from_utf8(lost.stdout).unwrap();
    assert!(
        text.contains("controlled lost build connection"),
        "{text:?}"
    );
}
