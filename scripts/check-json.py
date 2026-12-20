#!/usr/bin/env python3
"""Structured output, literal paths and cooperative stop on disposable fixtures."""
import json
from pathlib import Path
import subprocess as sp
import tempfile
from ssh_fixture import BIN, server
import os
import socket

with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
    root = Path(tmp)
    with server(root):
        env = dict(os.environ, PATH=tmp + ':' + os.environ['PATH'])
        src = root / "input 'name\n"
        src.write_bytes(os.urandom(16 << 20))
        def run(a, b, mode='local', ok=True, options=()):
            env['WHISK_TRANSPORT'] = 'direct' if mode == 'direct' else 'ssh'
            result = sp.run([BIN, '--json', *options, '--', a, b], env=env, cwd=root, stdin=sp.DEVNULL,
                            capture_output=True, timeout=30)
            events = [json.loads(line) for line in result.stdout.splitlines()]
            assert (result.returncode == 0) == ok and events, result.stderr
            if not ok:
                assert events[-1]['event'] == 'error' and events[-1]['message']
                return events[-1]['message']
            assert events[0]['event'] == 'route' and events[0]['transport'] == mode
            if mode == 'direct' and str(a).startswith('127.0.0.1:'):
                assert events[0]['receive_block_bytes'] == 256 * 1024
                assert events[0]['receive_queue_bytes'] == 2 * 1024 * 1024
            assert events[-1]['event'] == 'complete' and events[-1]['bytes'] == src.stat().st_size
            samples = events[1:-1]
            assert samples and all(e['event'] == 'progress' for e in samples)
            for key in ('bytes', 'elapsed_ms'):
                values = [e[key] for e in samples]
                assert values == sorted(values)
        # Verify machine-readable skip receipts from both endpoints, including
        # paths that cannot be safely displayed as a raw line of output.
        for base in (root, root / "remote"):
            tree = base / "special"
            tree.mkdir()
            os.mkfifo(tree / "pipe\nname")
            with socket.socket(socket.AF_UNIX) as sock:
                sock.bind(str(tree / "socket"))
            (tree / "broken").symlink_to("../missing")
            (tree / "data").write_text("ok")
        for source, dest, output in [
            ("special", "local", root / "local"),
            ("special", "127.0.0.1:push", root / "remote/push"),
            ("127.0.0.1:special", "pull", root / "pull")
        ]:
            result = sp.run([BIN, "--json", source, dest], env=env, cwd=root,
                            capture_output=True, timeout=30, check=True)
            events = [json.loads(line) for line in result.stdout.splitlines()]
            assert [(e["kind"], e["path"]) for e in events if e["event"] == "skipped"] == [
                ("named pipe", "pipe\nname"), ("Unix socket", "socket")], events
            assert events[-1]["event"] == "complete" and events[-1]["entries"] == 3
            assert sorted(os.listdir(output)) == ["broken", "data"]
            assert os.readlink(output / "broken") == "../missing"
            assert (output / "data").read_text() == "ok"
        run(src, 'a')
        run(src, 'a', ok=False)
        for mode in ['ssh', 'direct']:
            run(src, '127.0.0.1:' + mode, mode)
            run('127.0.0.1:' + mode, 'back-' + mode, mode)
            assert (root/('back-' + mode)).read_bytes() == src.read_bytes()
        assert 'already exists' in run(src, '127.0.0.1:direct', 'direct', ok=False)
        assert 'missing' in run('127.0.0.1:missing', 'out', 'direct', ok=False)
        incorrect = ['--expect-file', '0:0:1']
        run(src, '127.0.0.1:changed', 'direct', ok=False, options=incorrect)
        run('127.0.0.1:direct', 'out', 'direct', ok=False, options=incorrect)
        run(src, '127.0.0.1:changed', 'direct', ok=False,
            options=['--ssh-control', root / 'gone'])
        assert not (root/'out').exists() and not (root/'remote/changed').exists()
        big = root / 'large'
        with big.open('wb') as fp:
            fp.truncate(2 << 30)
        proc = sp.Popen([BIN,'--json',big,root/'cancelled'], stdout=sp.PIPE, stderr=sp.PIPE, env=env)
        assert json.loads(proc.stdout.readline())['event'] == 'route'
        assert json.loads(proc.stdout.readline())['event'] == 'progress'
        proc.terminate()
        out, err = proc.communicate(timeout=15)
        assert proc.returncode != 0 and not (root/'cancelled').exists()
        assert json.loads(out.splitlines()[-1])['event'] == 'error', err
        assert not list(root.glob('.whisk-*'))
        print('PASS JSON local, SSH, TLS, conflicts, cancellation and staging cleanup')
