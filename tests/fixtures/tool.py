#!/usr/bin/env python3
"""Controlled external tools; SSH runs real POSIX scripts in isolated homes."""
import json
import os
from pathlib import Path
import select
import subprocess
import sys

name = Path(sys.argv[0]).name
args = sys.argv[1:]
host = os.environ.get('MOCK_HOST', 'local')
with open(os.environ['MOCK_LOG'], 'a') as log:
    log.write(json.dumps({'tool': name, 'args': args, 'host': host}) + '\n')

def check_identity(arguments):
    expected = os.environ.get('REQUIRE_IDENTITY')
    if expected and ('-i' not in arguments or arguments[arguments.index('-i') + 1] != expected):
        print('missing explicit identity', file=sys.stderr)
        sys.exit(255)

if name == 'uname':
    print(os.environ.get('MOCK_OS', 'Linux') if args == ['-s'] else os.environ.get('MOCK_ARCH', 'x86_64'))
    sys.exit(0)

if name == 'rustc':
    mocked = host != 'local' or os.environ.get('MOCK_LOCAL_PROBE')
    native = os.environ.get('MOCK_RUST_TARGET', 'x86_64-unknown-linux-gnu')
    if mocked and args == ['-vV']:
        if native == 'none':
            sys.exit(1)
        print('rustc 1.100.0\nhost: ' + native)
        sys.exit(0)
    if mocked and args[:2] == ['--print', 'target-libdir']:
        # Answer from the mocked toolchain so target checks never depend on
        # which targets the developer's real rustc happens to have installed.
        target = args[args.index('--target') + 1] if '--target' in args else native
        libdir = Path(os.environ['MOCK_REMOTES']) / host / 'rustlib' / target / 'lib'
        if target == native:
            libdir.mkdir(parents=True, exist_ok=True)
            (libdir / 'libcore-mock.rlib').write_text('mock')
        print(libdir)
        sys.exit(0)
    os.execv(os.environ['REAL_RUSTC'], [os.environ['REAL_RUSTC']] + args)

if name == 'cargo':
    if (host != 'local' or os.environ.get('MOCK_LOCAL_PROBE')) and args == ['--version']:
        if os.environ.get('MOCK_NO_CARGO'):
            sys.exit(1)
        print('cargo 1.100.0')
        sys.exit(0)
    if not args or args[0] not in ('build', 'zigbuild', 'install'):
        os.execv(os.environ['REAL_CARGO'], [os.environ['REAL_CARGO']] + args)
    if os.environ.get('MOCK_CARGO_PROGRESS'):
        if os.environ.get('CARGO_TERM_PROGRESS_WHEN') != 'always' or not os.environ.get('CARGO_TERM_PROGRESS_WIDTH'):
            print('missing cargo progress env', file=sys.stderr)
            sys.exit(99)
        print('   Compiling dep v0.1.0 (/work/dep)', file=sys.stderr, flush=True)
        sys.stderr.write('    Building [=========>          ] 2/5: dep, app(bin)                   \r')
        sys.stderr.flush()
    if os.environ.get('MOCK_BARRIER'):
        base = Path(os.environ['MOCK_BARRIER'])
        release = os.open(base / (host + '-release'), os.O_RDWR)
        with open(base / (host + '-ready'), 'wb', buffering=0) as ready:
            ready.write(b'R')
        assert select.select([release], [], [], 15)[0], 'barrier timed out'
        assert os.read(release, 1) == b'G', 'build barrier was not released'
        os.close(release)
    if host == os.environ.get('FAIL_BUILD'):
        print('controlled compiler diagnostic', file=sys.stderr)
        sys.exit(42)
    if os.environ.get('MOCK_CARGO_PROGRESS'):
        print('    Finished `release` profile [optimized] target(s) in 0.10s', file=sys.stderr, flush=True)
    manifest = Path.cwd() / 'Cargo.toml'
    if '--path' in args:
        manifest = Path(args[args.index('--path') + 1]) / 'Cargo.toml'
    if '--manifest-path' in args:
        manifest = Path(args[args.index('--manifest-path') + 1]).resolve()
    target = Path(os.environ.get('CARGO_TARGET_DIR', 'target'))
    target.mkdir(parents=True, exist_ok=True)
    (target / 'cache-marker').write_text('preserved')
    bins = [args[i+1] for i, arg in enumerate(args) if arg == '--bin']
    for binary in bins:
        artifact = (target / ('unusual [artifact]*?\\ ' + binary)).resolve()
        artifact.write_text('built on ' + host + '\n')
        print(json.dumps({'reason': 'compiler-artifact',
            'package_id': 'path+file://' + str(manifest.parent) + '#app@0.1.0',
            'manifest_path': str(manifest),
            'target': {'kind':['bin'], 'crate_types':['bin'], 'name':binary,
                'src_path':str(manifest.parent / 'src/main.rs'), 'edition':'2024',
                'doc':True, 'doctest':False, 'test':True},
            'profile': {'opt_level':'3', 'debuginfo':0, 'debug_assertions':False,
                'overflow_checks':False, 'test':False},
            'features':[], 'filenames':[str(artifact)],
            'executable':str(artifact), 'fresh':False}))
    if args[0] == 'install':
        if os.environ.get('FAIL_CARGO_INSTALL'):
            print('controlled cargo installation failure', file=sys.stderr)
            sys.exit(43)
        root = Path(args[args.index('--root') + 1])
        (root / 'bin').mkdir(parents=True, exist_ok=True)
        for binary in bins:
            (root / 'bin' / binary).write_text('installed by cargo\n')
    sys.exit(0)

if name == 'ssh':
    check_identity(args)
    if '--' in args:
        separator = args.index('--')
        host = args[separator+1]
        script = args[separator+2]
    else:
        # rsync invokes SSH without -- and passes remote shell words separately.
        index = 0
        while args[index].startswith('-'):
            index += 2 if args[index] in ('-i', '-l', '-p', '-o') else 1
        host = args[index]
        script = ' '.join(args[index+1:])
    if host == os.environ.get('FAIL_SSH'):
        print('controlled SSH failure', file=sys.stderr)
        sys.exit(255)
    if host == os.environ.get('FAIL_PROBE') and 'cargo-ssh-deploy-os=' in script:
        print('controlled probe failure', file=sys.stderr)
        sys.exit(1)
    if host == os.environ.get('LOSE_BUILD') and '--message-format' in script:
        print('controlled lost build connection', file=sys.stderr)
        sys.exit(255)
    if os.environ.get('FAIL_RETRIEVE') and ' -- run ' in script and 'cat ' in script:
        print('controlled retrieval failure', file=sys.stderr)
        sys.exit(1)
    if host == os.environ.get('LOSE_CLEAN') and 'rm -rf ./target' in script:
        print('controlled lost clean connection', file=sys.stderr)
        sys.exit(255)
    home = Path(os.environ['MOCK_REMOTES']) / host
    home.mkdir(parents=True, exist_ok=True)
    os.environ['HOME'] = str(home)
    os.environ['MOCK_HOST'] = host
    # Keep mock Cargo first even when the machine has a real CARGO_HOME.
    os.environ['CARGO_HOME'] = str(home / '.cargo')
    if host == os.environ.get('FAIL_INSTALL') and 'mktemp' in script:
        print('controlled destination failure', file=sys.stderr)
        sys.exit(1)
    if host == os.environ.get('TRUNCATE_INSTALL') and 'mktemp' in script:
        data = sys.stdin.buffer.read()
        sys.exit(subprocess.run(['sh', '-c', script], input=data[:1], cwd=home).returncode)
    os.chdir(home)
    os.execvp('sh', ['sh', '-c', script])

if name == 'rsync':
    if os.environ.get('MOCK_LEGACY_RSYNC'):
        if any(arg in ('--protect-args', '--secluded-args') or
               (arg.startswith('-') and not arg.startswith('--') and
                's' in arg) for arg in args):
            print('rsync: invalid option -- s', file=sys.stderr)
            sys.exit(1)
    if '--server' in args:
        if os.environ.get('MOCK_LEGACY_RSYNC') and '--delete-excluded' in args:
            print('controlled openrsync delete-excluded failure', file=sys.stderr)
            sys.exit(1)
        if os.environ.get('FAIL_SYNC'):
            print('controlled rsync failure', file=sys.stderr)
            sys.exit(23)
        os.execv(os.environ['REAL_RSYNC'], [os.environ['REAL_RSYNC']] + args)
    if '--version' in args:
        print('rsync version 3.2.7 protocol version 31')
        sys.exit(0)
    # Exercise the real protocol and remote command quoting through mock SSH.
    if os.environ.get('MOCK_LEGACY_RSYNC'):
        args.insert(0, '--protocol=29')
    os.execv(os.environ['REAL_RSYNC'], [os.environ['REAL_RSYNC']] + args)

raise RuntimeError('unknown mock: ' + name)
