#!/usr/bin/env python3
"""Run the reviewed engine in both directions through a disposable sshd."""
import os
from pathlib import Path
import subprocess
import tempfile

from ssh_fixture import server


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    with server(root):
        control = root / 'master'
        cmd = [root / 'ssh', '-S', control]
        subprocess.run([*cmd, '-M', '-Nf', '127.0.0.1'], check=True, timeout=10)
        try:
            env = dict(os.environ, PATH=f'{root}:' + os.environ['PATH'],
                       WHISK_ENGINE_FIXTURE='sshd', WHISK_ENGINE_SSHD_SOCKET=str(control))
            subprocess.run(['cargo', 'test', '--locked', '--test', 'remote_sync',
                            '--', '--nocapture'], cwd=Path(__file__).resolve().parents[1],
                           env=env, check=True, timeout=150)
        finally:
            if control.exists():
                subprocess.run([*cmd, '-O', 'exit', '127.0.0.1'], timeout=10)
        assert not (root / 'remote/.local/bin/whisk').exists()
        peers = list((root / 'remote/.local/lib/pairsync').glob('*/engine-11/whisk'))
        assert len(peers) == 1
        peer = peers[0]
        protocol = subprocess.check_output([peer, '--whisk-engine-protocol'], text=True).strip()
        assert protocol == str(peer.parent.relative_to(root / 'remote/.local/lib'))
        for mode in ('--help', '--whisk-protocol'):
            assert subprocess.run([peer, mode], capture_output=True, timeout=5).returncode != 0
        assert not (peer.parent.parent / 'whisk').exists()
