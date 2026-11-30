#![warn(clippy::all, clippy::nursery, clippy::pedantic)]
#![cfg(unix)]

use std::{fs, os::unix::fs::symlink, process::Command};

use tempfile::TempDir;

const CONFIG: &str = r"
[local]
enabled = true
[builders.linux]
host = 'hydra'
[hosts.hydra]
builder = 'linux'
[hosts.'lab $(touch PWNED)']
builder = 'linux'
host = 'lab'
[groups]
servers = ['hydra']
";

struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("cargo-ssh-deploy");
        fs::create_dir(&config).unwrap();
        fs::write(config.join("config.toml"), CONFIG).unwrap();
        symlink(
            env!("CARGO_BIN_EXE_cargo-deploy"),
            root.path().join("cargo-deploy"),
        )
        .unwrap();
        Self { root }
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        let mut path = vec![self.root.path().to_path_buf()];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        command
            .current_dir(self.root.path())
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path());
        command
    }

    fn candidates(&self, words: &[&str]) -> Vec<String> {
        let output = self
            .command(env!("CARGO_BIN_EXE_cargo-deploy"))
            .args(["complete", &(words.len() - 1).to_string(), "--"])
            .args(words)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        output
            .stdout
            .split(|byte| *byte == 0)
            .skip(1)
            .step_by(2)
            .map(|value| String::from_utf8(value.to_vec()).unwrap())
            .collect()
    }

    fn shell(&self, shell: &str, words: &[&str]) -> Vec<String> {
        let output = self
            .command(env!("CARGO_BIN_EXE_cargo-deploy"))
            .args(["deploy", "completions", shell])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stderr, [] as [u8; 0]);
        let script = String::from_utf8(output.stdout).unwrap();
        let (setup, invoke) = match shell {
            "bash" => (
                r"
_original_cargo() { COMPREPLY=(original-cargo); }
complete -F _original_cargo cargo
_known_hosts_real() { COMPREPLY=(ssh-host); }
",
                r#"
COMP_WORDS=("$@")
COMP_CWORD=$(($#-1))
COMP_WORDBREAKS=
if [[ $1 == cargo ]]; then
    _cargo_deploy_dispatch
else
    _cargo-deploy
fi
printf '%s\0' "${COMPREPLY[@]}"
"#,
            ),
            "zsh" => (
                r#"
autoload -Uz compinit
compinit -i -D
_original_cargo() { compadd -- original-cargo; }
compdef _original_cargo cargo
compadd() { shift; printf '%s\0' "$@"; }
_ssh_hosts() { compadd -- ssh-host; }
compset() { return 1; }
"#,
                r#"
words=("$@")
CURRENT=$#words
if [[ $1 == cargo ]]; then
    _cargo_deploy_dispatch
else
    _cargo-deploy
fi
"#,
            ),
            _ => unreachable!(),
        };
        // Source twice to detect recursive delegation after shell reloads.
        let script = format!("{setup}\n{script}\n{script}\n{invoke}");
        let output = self
            .command(shell)
            .args(["-f", "-c", &script, "completion-test"])
            .args(words)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        assert!(!self.root.path().join("PWNED").exists());
        output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|value| !value.is_empty())
            .map(|value| String::from_utf8(value.to_vec()).unwrap())
            .collect()
    }
}

#[test]
fn completion_uses_command_and_value_context() {
    let fixture = Fixture::new();
    let top = fixture.candidates(&["cargo-deploy", ""]);
    for name in ["add", "add-local", "list", "clean", "completions", "--host"] {
        assert!(top.iter().any(|value| value == name), "{top:?}");
    }
    assert!(!top.iter().any(|value| value == "complete"));
    let clean = fixture.candidates(&["cargo-deploy", "clean", "--"]);
    assert!(clean.contains(&"--host".into()));
    assert!(!clean.contains(&"--builder".into()));
    assert!(!clean.contains(&"--package".into()));
    assert_eq!(
        fixture.candidates(&["cargo-deploy", "--host", "hy"]),
        ["hydra"]
    );
    assert_eq!(
        fixture.candidates(&["cargo-deploy", "--host=hy"]),
        ["--host=hydra"]
    );
    assert_eq!(
        fixture.candidates(&["cargo-deploy", "clean", "--group", "s"]),
        ["servers"]
    );
    assert_eq!(
        fixture.candidates(&["cargo-deploy", "add", "--builder", "li"]),
        ["linux"]
    );
    assert_eq!(
        fixture.candidates(&["cargo-deploy", "--host", "lo"]),
        ["local"]
    );
    assert_eq!(
        fixture.candidates(&["cargo-deploy", "completions", "z"]),
        ["zsh"]
    );
    assert_eq!(
        fixture.candidates(&["cargo-deploy", "add", "--name", "li"]),
        Vec::<String>::new()
    );
}

#[test]
fn configuration_is_live_and_override_is_respected() {
    let fixture = Fixture::new();
    let config = fixture.root.path().join("override config.toml");
    fs::write(&config, "[local]\nenabled=true").unwrap();
    let config = config.to_str().unwrap();
    for words in [
        vec!["cargo-deploy", "--config", config, "clean", "--host", ""],
        vec!["cargo-deploy", "clean", "--config", config, "--host", ""],
    ] {
        assert_eq!(fixture.candidates(&words), ["local"]);
    }
    let flag = format!("--config={config}");
    assert_eq!(
        fixture.candidates(&["cargo-deploy", &flag, "--host", ""]),
        ["local"]
    );
    fs::write(config, "").unwrap();
    assert_eq!(
        fixture.candidates(&["cargo-deploy", &flag, "--host", ""]),
        Vec::<String>::new()
    );
    for bad in ["[bad", "unknown = true"] {
        fs::write(config, bad).unwrap();
        assert_eq!(
            fixture.candidates(&["cargo-deploy", &flag, "--host", ""]),
            Vec::<String>::new()
        );
        assert!(
            fixture
                .candidates(&["cargo-deploy", &flag, "--h"])
                .contains(&"--host".into())
        );
    }
    fs::remove_file(config).unwrap();
    assert_eq!(
        fixture.candidates(&["cargo-deploy", &flag, "--host", ""]),
        Vec::<String>::new()
    );
}

#[test]
fn shell_adapters_route_cargo_and_preserve_literal_values() {
    let fixture = Fixture::new();
    for shell in ["bash", "zsh"] {
        if Command::new(shell).arg("--version").output().is_err() {
            eprintln!("skipping {shell} adapter: shell is not installed");
            continue;
        }
        for words in [
            vec!["cargo", "deploy", "--host", "hy"],
            vec!["cargo", "+stable", "deploy", "--host", "hy"],
            vec!["cargo", "--color", "auto", "deploy", "--host", "hy"],
            vec!["cargo-deploy", "--host", "hy"],
        ] {
            assert_eq!(fixture.shell(shell, &words), ["hydra"]);
        }
        assert_eq!(
            fixture.shell(shell, &["cargo", "build", "--"]),
            ["original-cargo"]
        );
        assert_eq!(
            fixture.shell(shell, &["cargo", "deploy", "--host", "lab"]),
            ["lab $(touch PWNED)"]
        );
        assert_eq!(
            fixture.shell(shell, &["cargo", "deploy", "add", "ssh"]),
            ["ssh-host"]
        );
        assert_eq!(
            fixture.shell(shell, &["cargo", "deploy", "add", "one", "ssh"]),
            ["ssh-host"]
        );
    }
}

#[test]
fn generation_needs_no_configuration_or_workspace() {
    let fixture = Fixture::new();
    for shell in ["bash", "zsh"] {
        let output = fixture
            .command(env!("CARGO_BIN_EXE_cargo-deploy"))
            .env_remove("HOME")
            .env_remove("XDG_CONFIG_HOME")
            .args(["--config", "missing", "completions", shell])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_ne!(output.stdout, [] as [u8; 0]);
    }
    let output = fixture
        .command(env!("CARGO_BIN_EXE_cargo-deploy"))
        .args(["completions", "fish"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn interactive_tab_insertion_quotes_names_and_config_paths() {
    for shell in ["bash", "zsh"] {
        if Command::new(shell).arg("--version").output().is_err() {
            eprintln!("skipping {shell} terminal: shell is not installed");
            continue;
        }
        let output = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/completion_terminal.py"
            ))
            .args([env!("CARGO_BIN_EXE_cargo-deploy"), shell])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
}
