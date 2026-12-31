"""Exercise real Tab insertion/quoting in isolated interactive shells."""
import os
from pathlib import Path
import pty
import select
import subprocess
import sys
import tempfile
import time

binary, shell = sys.argv[1:]
with tempfile.TemporaryDirectory(prefix="cargo-deploy-completion-") as tmp:
    root = Path(tmp)
    (root / "cargo-deploy").symlink_to(binary)
    (root / "cargo-ssh-deploy").mkdir()
    (root / "cargo-ssh-deploy/config.toml").write_text("""[builders.b]
host = 'hydra'
[hosts.hydra]
builder = 'b'
[hosts.'lab $(touch PWNED)']
builder = 'b'
host = 'lab'
""")
    (root / "override config.toml").write_text("[local]\nenabled=true\n")
    (root / ".ssh").mkdir()
    (root / ".ssh/config").write_text(
        "Host zzhydra\n  HostName example.invalid\n"
    )
    script = subprocess.check_output([binary, "completions", shell]).decode()
    init = "autoload -Uz compinit; compinit -i -D\n" if shell == "zsh" else ""
    # This observer replaces Cargo so accepting a line cannot deploy anything.
    setup = root / "setup"
    setup.write_text(init + script + """
cargo() { printf 'ARG:%s\\0' "$@"; printf '\\n'; }
PS1='READY> '
""")
    env = dict(os.environ, HOME=tmp, XDG_CONFIG_HOME=tmp, TERM="xterm",
               PATH=tmp + os.pathsep + os.environ["PATH"])
    args = ([shell, "--noprofile", "--norc", "-i"] if shell == "bash"
            else [shell, "-f", "-i"])
    master, slave = pty.openpty()
    process = subprocess.Popen(args, stdin=slave, stdout=slave, stderr=slave,
                               cwd=tmp, env=env)
    os.close(slave)

    def prompt():
        data = b""
        deadline = time.monotonic() + 10
        while b"READY> " not in data:
            remaining = deadline - time.monotonic()
            if (remaining <= 0 or
                    not select.select([master], [], [], remaining)[0]):
                raise AssertionError((shell, "prompt timeout", data))
            data += os.read(master, 65536)
        return data

    def check(line, arguments):
        os.write(master, line + b"\n")
        output = prompt()
        expected = b"".join(b"ARG:" + arg + b"\0" for arg in arguments)
        assert expected in output, (shell, line, expected, output)
        assert not (root / "PWNED").exists(), output

    try:
        os.write(master, f"source {setup}\n".encode())
        prompt()
        check(b"cargo deploy --host hy\t", [b"deploy", b"--host", b"hydra"])
        check(b"cargo deploy --host lab\t",
              [b"deploy", b"--host", b"lab $(touch PWNED)"])
        for path in [b'"override config.toml"', b"override\\ config.toml"]:
            check(b"cargo deploy --config " + path + b" --host l\t",
                  [b"deploy", b"--config", b"override config.toml",
                   b"--host", b"local"])
        check(b"cargo deploy --config override\t",
              [b"deploy", b"--config", b"override config.toml"])
        if shell == "zsh":
            check(b"cargo deploy --host=hy\t", [b"deploy", b"--host=hydra"])
            check(b"cargo deploy add mike@zz\t",
                  [b"deploy", b"add", b"mike@zzhydra"])
    finally:
        # Interactive Zsh can ignore TERM; always close and reap the child.
        process.kill()
        process.wait(timeout=10)
        os.close(master)
