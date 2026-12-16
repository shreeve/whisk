#!/usr/bin/env python3
"""Measure complete SSH copies, including login, on an isolated loopback sshd."""
import contextlib
import filecmp
import gzip
import os
from pathlib import Path
import queue
import resource
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time

from ssh_fixture import run, server

MIB = 1024 * 1024


def delay(src, dst, seconds, mbps):
    # Pipeline in-flight data. Sleeping on each read would also cap bandwidth.
    pending = queue.Queue(512)

    def receive():
        next_free = 0
        try:
            while True:
                data = src.recv(128 * 1024)
                if not data:
                    break
                next_free = max(next_free, time.monotonic())
                if mbps:
                    next_free += len(data) * 8 / (mbps * 1e6)
                pending.put((next_free + seconds, data))
        except OSError:
            pass
        finally:
            pending.put(None)

    threading.Thread(target=receive, daemon=True).start()
    while True:
        item = pending.get()
        if item is None:
            break
        deadline, data = item
        left = deadline - time.monotonic()
        if left > 0:
            time.sleep(left)
        try:
            dst.sendall(data)
        except OSError:
            break
    with contextlib.suppress(OSError):
        dst.shutdown(socket.SHUT_WR)


@contextlib.contextmanager
def link(port, rtt, mbps=0):
    if not rtt and not mbps:
        yield port
        return
    with socket.socket() as listener:
        listener.bind(('127.0.0.1', 0))
        listener.listen()
        def proxy():
            with listener.accept()[0] as client, socket.create_connection(('127.0.0.1', port)) as host:
                for sock in (client, host):
                    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                up = threading.Thread(target=delay, args=(client, host, rtt / 2000, mbps))
                up.start()
                delay(host, client, rtt / 2000, mbps)
                up.join()
        thread = threading.Thread(target=proxy, daemon=True)
        thread.start()
        yield listener.getsockname()[1]
        thread.join(timeout=3)
        assert not thread.is_alive()


def cpu():
    stats = resource.getrusage(resource.RUSAGE_CHILDREN)
    return stats.ru_utime + stats.ru_stime


def measure(root, port, kind, data, rtt, compression, width, direction, trial, mbps=0):
    home = root / 'remote'
    push = direction == 'push'
    src, dst = ('data', 'loop:out') if push else ('loop:data', 'out')
    copy = (home if push else root) / 'out'
    with link(port, rtt, mbps) as target:
        before = cpu()
        start = time.monotonic()
        log = run(root, src, dst, width, compression=compression, port=target)
        elapsed = time.monotonic() - start
        cost = cpu() - before
    assert filecmp.cmp(data, copy, shallow=False)
    copy.unlink()
    rate = data.stat().st_size / 1e6 / elapsed
    lanes = log.split('archive bytes over ')[1].split()[0]
    print(f'{kind},{data.stat().st_size},{rtt},{compression},{lanes},{direction},{trial},{elapsed:.4f},{cost:.4f},{rate:.1f}', flush=True)


def raw_ssh(root, port, rtt, direction, trial):
    # One OpenSSH session without Whisk, archives, disks or compression.
    size = 256 * MIB
    with link(port, rtt) as target:
        cmd = ['ssh', '-T', '-F', root / 'config', '-oCompression=no', '-p', str(target), '--', 'loop']
        before = cpu()
        start = time.monotonic()
        if direction == 'push':
            block = bytes(MIB)
            with sp.Popen(cmd + ['wc -c'], stdin=sp.PIPE, stdout=sp.PIPE) as proc:
                for _ in range(256):
                    proc.stdin.write(block)
                proc.stdin.close()
                assert int(proc.stdout.read()) == size
                assert proc.wait(timeout=30) == 0
        else:
            sp.run(cmd + ['dd if=/dev/zero bs=1048576 count=256 2>/dev/null'],
                   stdout=sp.DEVNULL, stdin=sp.DEVNULL, check=True, timeout=30)
        elapsed = time.monotonic() - start
        cost = cpu() - before
    print(f'raw-ssh,{size},{rtt},no,1,{direction},{trial},{elapsed:.4f},{cost:.4f},{size/1e6/elapsed:.1f}', flush=True)


def speed(root, port, data):
    with data.open('wb') as out:
        for _ in range(256):
            out.write(os.urandom(MIB))
    config = root / 'config'
    base = config.read_text()
    for rtt in (0, 20):
        for trial in range(1, 4):
            for direction in ('push', 'pull'):
                config.write_text(base)
                raw_ssh(root, port, rtt, direction, trial)
                measure(root, port, 'binary', data, rtt, 'no', 8, direction, trial)
                config.write_text(base + '    Ciphers aes128-gcm@openssh.com\n')
                measure(root, port, 'binary-aes128', data, rtt, 'no', 4 if rtt else 1, direction, trial)
                if rtt:
                    measure(root, port, 'binary-aes128', data, rtt, 'no', 8, direction, trial)


def bench(root, port):
    print('input,bytes,added_rtt_ms,ssh_compression,channels,direction,trial,seconds,client_cpu_s,MB_s', flush=True)
    data = root / 'data'
    data.write_bytes(b'warmup')
    run(root, 'data', 'loop:warmup', 1)
    # Same source inode on either side. Each transfer gets a new output.
    os.link(data, root / 'remote/data')
    if '--speed' in sys.argv:
        return speed(root, port, data)
    if '--limited' in sys.argv:
        chunk = b''.join(f'2026-01-01T12:34:{i%60:02} GET /assets/photo-{i}.jpg status=200 bytes={123*i}\n'.encode() for i in range(20000))
        data.write_bytes(chunk[:MIB] * 16)
        for trial in range(1, 4):
            for compression in ['no', 'yes']:
                for direction in ('push','pull'):
                    measure(root, port, 'text-100Mbps', data, 20, compression, 'auto', direction, trial, 100)
        return
    for kind in ('binary', 'text', 'gzip'):
        with data.open('wb') as out:
            if kind == 'binary':
                for _ in range(256):
                    out.write(os.urandom(MIB))
            elif kind == 'text':
                chunk = b''.join(f'2026-01-01T12:34:{i%60:02} GET /assets/photo-{i}.jpg status=200 bytes={123*i}\n'.encode() for i in range(20000))
                for _ in range(64):
                    out.write(chunk[:MIB])
            else:
                for _ in range(64):
                    out.write(gzip.compress(os.urandom(MIB), compresslevel=1))
        for rtt in (0, 20):
            for trial in range(1, 4):
                for width in ((1, 4) if trial % 2 else (4, 1)):
                    for compression in (['no'] if kind == 'binary' else ['no', 'yes']):
                        for direction in ('push', 'pull'):
                            measure(root, port, kind, data, rtt, compression, width, direction, trial)


if __name__ == '__main__':
    with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
        root = Path(tmp)
        with server(root) as port:
            bench(root, port)
