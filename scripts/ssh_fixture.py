#!/usr/bin/env python3
"""Disposable loopback SSH integration tests. No real host or user keys."""
import contextlib
import os
from pathlib import Path
import shutil
import socket
import subprocess as sp
import tempfile
import time

BIN = Path(__file__).resolve().parents[1] / 'target/release/whisk'


def executable(path, text):
    path.write_text('#!/bin/sh\nset -eu\n' + text)
    path.chmod(0o700)


@contextlib.contextmanager
def server(root, sessions=10):
    # Keep all helper installs, keys, and paths inside the fixture, even if
    # the system sshd ignores HOME supplied via the client environment.
    home = root / 'remote'
    home.mkdir()
    for key in ('host', 'client'):
        sp.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', root / key], check=True)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    executable(root / 'run', f'''export HOME="{home}"
cd "$HOME"
exec /bin/sh -c "$SSH_ORIGINAL_COMMAND"
''')
    (root / 'server').write_text(f'''Port {port}
ListenAddress 127.0.0.1
HostKey {root}/host
PidFile none
UsePAM no
PasswordAuthentication no
KbdInteractiveAuthentication no
AuthenticationMethods publickey
AuthorizedKeysFile {root}/client.pub
StrictModes no
DisableForwarding yes
MaxSessions {sessions}
ForceCommand {root}/run
''')
    (root / 'known').write_text('testhost ' + (root / 'host.pub').read_text())
    (root / 'config').write_text(f'''Host loop 127.0.0.1
    HostName 127.0.0.1
    Port {port}
    HostKeyAlias testhost
    UserKnownHostsFile {root}/known
    GlobalKnownHostsFile /dev/null
    StrictHostKeyChecking yes
    IdentityFile {root}/client
    IdentitiesOnly yes
    IdentityAgent none
    BatchMode yes
    ConnectTimeout 5
''')
    executable(root / 'ssh', f'exec "{shutil.which("ssh")}" -F "{root}/config" -oCompression=${{TEST_COMPRESSION:-no}} -p "${{TEST_PORT:-{port}}}" "$@"\n')
    daemon = shutil.which('sshd') or '/usr/sbin/sshd'
    with (root / 'log').open('wb') as log:
        process = sp.Popen([daemon, '-D', '-e', '-f', root / 'server'], stderr=log, stdin=sp.DEVNULL)
        try:
            for _ in range(100):
                if 'Server listening' in (root / 'log').read_text():
                    break
                if process.poll() is not None:
                    raise RuntimeError((root / 'log').read_text())
                time.sleep(.02)
            else:
                raise RuntimeError('loopback sshd failed to start')
            yield port
        finally:
            process.terminate()
            process.wait(timeout=5)


def run(root, src, dst, width='auto', ok=True, compression='no', port=None, expect=None, transport='ssh', options=()):
    env = dict(os.environ, PATH=f'{root}:' + os.environ['PATH'], WHISK_SSH_CHANNELS=str(width),
               WHISK_TRANSPORT=transport, TEST_COMPRESSION=compression, TEST_PORT=str(port or ''))
    sources = src if isinstance(src, list) else [src]
    args = [BIN, '-v', *options, '--', *sources, dst]
    result = sp.run(args, stdin=sp.DEVNULL, capture_output=True, cwd=root, env=env, timeout=45)
    log = result.stderr.decode(errors='replace')
    assert (result.returncode == 0) == ok and not result.stdout, (args, result.returncode, log)
    if ok and transport == 'direct':
        assert 'over direct TLS 1.3' in log, log
    elif ok and width != 'auto':
        assert f'over {expect or width} SSH channel' in log, log
    return log
