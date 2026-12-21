#!/usr/bin/env python3
"""Opt-in Mac-to-Mac check. Only writes unique temporary paths. Requires a working SSH login."""
import hashlib
import os
from pathlib import Path
import re
import statistics
import subprocess as sp
import sys
import tempfile
import time

BIN = Path(__file__).resolve().parents[1] / 'target/release/whisk'


def check(host):
    if not __debug__ or not re.fullmatch(r'[a-zA-Z0-9_][a-zA-Z0-9_@.+-]+', host):
        raise ValueError('Run with assertions enabled and a valid SSH host')
    def ssh(cmd):
        return sp.check_output(['ssh', '-oBatchMode=yes', '--', host, cmd], text=True, timeout=45).strip()

    ports = sp.check_output(['/usr/sbin/networksetup', '-listallhardwareports'], text=True)
    bridge = re.search(r'Hardware Port: Thunderbolt Bridge\nDevice: (bridge\d+)', ports)[1]

    def counters():
        fields = sp.check_output(['/usr/sbin/netstat', '-ibnI', bridge], text=True).splitlines()[1].split()
        return int(fields[6]), int(fields[9])

    def copy(src, dst, expect='Thunderbolt Bridge', mode='auto', ok=True):
        env = dict(os.environ, WHISK_SSH_CHANNELS='auto', WHISK_TRANSPORT=mode)
        before = counters()
        start = time.monotonic()
        result = sp.run([BIN, '-v', '--', src, dst], env=env, stdin=sp.DEVNULL,
                        capture_output=True, text=True, timeout=90)
        elapsed = time.monotonic() - start
        after = counters()
        assert (result.returncode == 0) == ok and expect in result.stderr, result.stderr
        return elapsed, tuple(y - x for x, y in zip(before, after))

    size = 1 << 30
    with tempfile.TemporaryDirectory() as folder:
        root = Path(folder)
        src = root / 'input'
        block = os.urandom(1 << 20)
        digest = hashlib.sha256()
        with src.open('wb') as f:
            for _ in range(size // len(block)):
                f.write(block)
                digest.update(block)
        remote = ssh('mktemp -d /private/tmp/whisk-bridge.XXXXXXXX')
        if not re.fullmatch(r'/private/tmp/whisk-bridge\.[A-Za-z0-9]{8}', remote):
            raise RuntimeError('Unexpected remote scratch path')
        target = host + ':' + remote
        try:
            for n, mode, expect in [(1024, 'auto', 'SSH channel'), (8 << 20, 'ssh', 'SSH channel'),
                                    (8 << 20, 'auto', 'Thunderbolt Bridge')]:
                small = root / 'small'
                small.write_bytes(block[:n] * max(1, n // len(block)))
                remote_file = target + f'/small-{n}-{mode}'
                copy(small, remote_file, expect, mode)
                back = root / 'returned'
                copy(remote_file, back, expect, mode)
                assert back.read_bytes() == small.read_bytes()
                back.unlink()
            print('PASS small-file SSH, forced SSH, automatic at 8.388608 MB', flush=True)
            pushes, pulls = [], []
            for i in range(5):
                path = f'{remote}/payload{i}'
                addr = host + ':' + path
                dst = root / 'back'
                up, (_, sent) = copy(src, addr)
                assert ssh(f'/usr/bin/shasum -a 256 {path}').split()[0] == digest.hexdigest()
                down, (received, _) = copy(addr, dst)
                with dst.open('rb') as f:
                    returned = hashlib.sha256()
                    for chunk in iter(lambda: f.read(1 << 20), b''):
                        returned.update(chunk)
                    assert returned.digest() == digest.digest()
                assert sent >= size and received >= size, (sent, received)
                pushes.append(size/up/1e9)
                pulls.append(size/down/1e9)
                print(f'{i+1}: {pushes[-1]:.3f} push {pulls[-1]:.3f} pull GB/s, {sent} tx {received} rx', flush=True)
                if i == 0:
                    copy(src, addr, 'already exists', ok=False)
                    copy(addr, dst, 'already exists', ok=False)
                dst.unlink()
                ssh(f'unlink {path}')
            print(f'Medians {statistics.median(pushes):.3f} push {statistics.median(pulls):.3f} pull GB/s')
        finally:
            ssh('find ' + remote + ' -depth -delete')


if __name__ == '__main__':
    check(sys.argv[1])
