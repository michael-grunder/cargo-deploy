"""Capture a command's real terminal output without changing test-runner FDs."""
import errno
import os
import pty
import subprocess
import sys

master, slave = pty.openpty()
try:
    process = subprocess.Popen(sys.argv[1:], stdin=subprocess.DEVNULL,
                               stdout=slave, stderr=slave)
finally:
    os.close(slave)
try:
    while True:
        try:
            data = os.read(master, 65536)
        except OSError as error:
            if error.errno == errno.EIO:
                break
            raise
        if not data:
            break
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()
finally:
    os.close(master)
sys.exit(process.wait())
