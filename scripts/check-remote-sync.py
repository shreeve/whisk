#!/usr/bin/env python3
"""Run the reviewed engine in both directions through a disposable sshd."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

from ssh_fixture import server


# Compile before opening the connection. Apply each timeout directly to
# the test process: killing Cargo alone leaves its test using the fixture.
project = Path(__file__).resolve().parents[1]
build = subprocess.run(
    ['cargo', 'test', '--locked', '--no-run', '--lib', '--test', 'recovery_management',
     '--test', 'remote_sync', '--message-format=json-render-diagnostics'],
    cwd=project, check=True, stdout=subprocess.PIPE, text=True, timeout=600)
tests = {}
for line in build.stdout.splitlines():
    msg = json.loads(line)
    if msg.get('executable') and msg['profile']['test']:
        tests[msg['target']['name']] = msg['executable']
if tests.keys() != {'whisk', 'recovery_management', 'remote_sync'}:
    raise RuntimeError(f'unexpected test targets: {sorted(tests)}')

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    with server(root):
        control = root / 'master'
        cmd = [root / 'ssh', '-S', control]
        subprocess.run([*cmd, '-M', '-Nf', '127.0.0.1'], check=True, timeout=10)
        try:
            env = dict(os.environ, PATH=f'{root}:' + os.environ['PATH'],
                       WHISK_ENGINE_FIXTURE='sshd', WHISK_ENGINE_SSHD_SOCKET=str(control))
            subprocess.run([tests['recovery_management'], '--exact',
                            'detailed_recovery_spills_and_prioritizes_uncertainty'],
                           cwd=project, env=env, check=True, timeout=150)
            peers = list((root / 'remote/.local/lib/pairsync').glob('*/engine-15/whisk'))
            assert len(peers) == 1
            subprocess.run([tests['whisk'], '--exact',
                            'sync::apply::tests::interrupted_linked_replacements_account_for_both_inodes'],
                           cwd=project,
                           env=dict(env, WHISK_TEST_HELPER=str(peers[0])), check=True, timeout=150)
            subprocess.run([tests['remote_sync'], '--nocapture'], cwd=project,
                           env=env, check=True, timeout=150)
        finally:
            if control.exists():
                subprocess.run([*cmd, '-O', 'exit', '127.0.0.1'], timeout=10)
        assert not (root / 'remote/.local/bin/whisk').exists()
        peers = list((root / 'remote/.local/lib/pairsync').glob('*/engine-15/whisk'))
        assert len(peers) == 1
        peer = peers[0]
        protocol = subprocess.check_output([peer, '--whisk-engine-protocol'], text=True).strip()
        assert protocol == str(peer.parent.relative_to(root / 'remote/.local/lib'))
        for mode in ('--help', '--whisk-protocol'):
            assert subprocess.run([peer, mode], capture_output=True, timeout=5).returncode != 0
        assert not (peer.parent.parent / 'whisk').exists()
