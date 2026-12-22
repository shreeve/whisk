#!/usr/bin/env python3
"""Test release Whisk against a temporary loopback sshd, including failure paths."""
import filecmp
import json
import os
import socket
import subprocess as sp
from pathlib import Path
import tempfile
import time

from ssh_fixture import BIN, executable, run, server


def check_tree(source, copy):
    files = {p.relative_to(source) for p in source.rglob('*')}
    assert files == {p.relative_to(copy) for p in copy.rglob('*')}
    for path in files | {Path('.')}:
        a, b = source / path, copy / path
        assert a.lstat().st_mode == b.lstat().st_mode, path
        assert a.lstat().st_mtime_ns == b.lstat().st_mtime_ns, path
        if a.is_symlink():
            assert os.readlink(a) == os.readlink(b)
        elif a.is_file():
            assert filecmp.cmp(a, b, shallow=False), path
    assert (copy / 'file').samefile(copy / 'sub/hard')
    assert not (source / 'file').samefile(copy / 'file')


def clean(root):
    # The far side can still be unwinding a broken pipe when ssh returns.
    for _ in range(100):
        leftover = list(root.rglob('.whisk-*'))
        if not leftover:
            return
        time.sleep(.02)
    raise AssertionError(leftover)


def check(root):
    home = root / 'remote'
    helper = home / '.local/bin/whisk'
    fixture = root / 'local'
    (fixture / 'sub/empty').mkdir(parents=True)
    (fixture / 'file').write_bytes(os.urandom(17 * 1024 * 1024 + 73))
    (fixture / 'file').chmod(0o751)
    os.link(fixture / 'file', fixture / 'sub/hard')
    (fixture / 'sub/link').symlink_to('../file')
    (fixture / '.hidden').write_bytes(b'')
    (fixture / ('a' * 173)).write_bytes(b'pax')
    (fixture / 'café\nquotes \' " $HOME').write_text('unicode')
    for i in range(1025):
        (fixture / f'sub/f{i}').write_bytes(bytes([i % 251]) * (i + 1))
    # A first-install push must use the same file creation mask as a warm helper.
    run(root, ['local', 'local/.hidden'], 'loop:first-batch', 1)
    check_tree(fixture, home / 'first-batch/local')
    for width in (1, 4, 'auto'):
        path = f'copy{width}'
        run(root, 'local/file', 'loop:' + path, width)
        assert filecmp.cmp(fixture / 'file', home / path, shallow=False)
        assert filecmp.cmp(BIN, helper, shallow=False)
        stamp = helper.stat().st_ino
        run(root, 'loop:' + path, 'back' + path, width)
        assert helper.stat().st_ino == stamp
        assert filecmp.cmp(fixture / 'file', root / ('back' + path), shallow=False)
    print('PASS  install, reuse, single file, 1/4/auto push and pull', flush=True)

    for width in (1, 4):
        name = f"set{width} ' ; $(touch BAD)\n"
        (home / name).mkdir()
        (root / name).mkdir()
        run(root, 'local/', 'loop:' + name + '/', width)
        check_tree(fixture, home / name / 'local')
        run(root, 'loop:' + str(home / name / 'local'), name + '/', width)
        check_tree(fixture, root / name / 'local')
        assert not (home / 'BAD').exists() and not (root / 'BAD').exists()
    run(root, 'local/.hidden', 'loop:empty')
    run(root, 'loop:empty', 'zero')
    assert not (root / 'zero').stat().st_size
    print('PASS  directories, destination slashes, shell characters, metadata, links and empty files', flush=True)

    (root / 'note').write_bytes(b'one session')
    for mode, width in [('ssh', 1), ('ssh', 4), ('direct', 'auto')]:
        name = f'batch-{mode}-{width}'
        remote = f'127.0.0.1:{name}'
        (home / name).mkdir()
        run(root, ['local', 'note'], remote + '/', width, transport=mode)
        check_tree(fixture, home / name / 'local')
        assert (home / name / 'note').read_bytes() == b'one session'
        sources = [remote + '/note', remote + '/local']
        run(root, sources, name, width, transport=mode)
        check_tree(fixture, root / name / 'local')
        assert (root / name / 'note').read_bytes() == b'one session'
        for src, dst, directory in [
            (['local/file', 'note'], remote, home / name),
            ([remote + '/local/file', remote + '/note'], name, root / name),
        ]:
            log = run(root, src, dst, width, ok=False, transport=mode)
            assert 'already exists' in log, log
            assert not (directory / 'file').exists()
            assert (directory / 'note').read_bytes() == b'one session'
        clean(root)
    print('PASS  multi-source push, pull, and conflicts over SSH and direct TLS', flush=True)

    # Require the direct transport so SSH fallback cannot mask a broken TLS path.
    run(root, 'local', '127.0.0.1:tls', transport='direct')
    check_tree(fixture, home / 'tls')
    run(root, '127.0.0.1:tls', 'received', transport='direct')
    check_tree(fixture, root / 'received')
    run(root, 'local/.hidden', '127.0.0.1:empty-tls', transport='direct')
    run(root, '127.0.0.1:empty-tls', 'zero-tls', transport='direct')
    assert (root / 'zero-tls').stat().st_size == 0
    run(root, 'local/file', '127.0.0.1:tls', ok=False, transport='direct')
    run(root, '127.0.0.1:tls', 'received', ok=False, transport='direct')
    log = run(root, 'local/file', '127.0.0.1:auto', transport='auto')
    assert 'SSH channel' in log
    assert filecmp.cmp(fixture / 'file', home / 'auto', shallow=False)
    print('PASS  direct TLS trees, empty files, conflicts and automatic SSH selection', flush=True)

    for src, dst in [('local/file', 'loop:copy1'), ('loop:copy1', 'backcopy1'),
                     ('local/file', 'loop:missing/out'), ('loop:copy1', 'missing/out'),
                     ('local/file/', 'loop:nope'), ('loop:copy1/', 'nope'),
                     ('loop:missing', 'nope'), ('missing', 'loop:nope'),
                     ('loop:copy1', 'loop:nope')]:
        run(root, src, dst, ok=False)
    assert filecmp.cmp(home / 'copy1', root / 'backcopy1', shallow=False)
    for base in (root, home):
        links = base / 'links'
        (links / 'sub/.rip').mkdir(parents=True)
        (links / 'a').symlink_to('/outside/whisk-test')
        (links / 'b').symlink_to('../escape')
        (links / 'sub/safe').symlink_to('../z')
        (links / 'sub/.rip/generated').write_bytes(b'hidden')
        os.link(fixture / 'file', links / 'z')
        (base / 'pipe').mkdir()
        with socket.socket(socket.AF_UNIX) as sock:
            sock.bind(str(base / 'pipe/socket'))
        os.mkfifo(links / 'fifo')
    for mode, width in [('ssh', 1), ('ssh', 4), ('direct', 'auto')]:
        name = f'sockets-{mode}-{width}'
        for src, dst, output in [('pipe', '127.0.0.1:' + name, home / name),
                                 ('127.0.0.1:pipe', name, root / name)]:
            log = run(root, src, dst, width, transport=mode)
            assert 'skipped Unix socket "socket"' in log, log
            assert output.is_dir() and not (output / 'socket').exists()
            clean(root)
        for keep in (False, True):
            name = f'links-{mode}-{width}-{keep}'
            opts = ('--exclude', '.rip') if keep else ()
            for src, dst, output in [('links', '127.0.0.1:' + name, home / name),
                                     ('127.0.0.1:links', name, root / name)]:
                log = run(root, src, dst, width, transport=mode, options=opts)
                assert 'skipped named pipe "fifo"' in log and not (output / 'fifo').exists()
                assert 'symlink' not in log, log
                assert filecmp.cmp(fixture / 'file', output / 'z', shallow=False)
                assert os.readlink(output / 'sub/safe') == '../z'
                assert os.readlink(output / 'a') == '/outside/whisk-test'
                assert os.readlink(output / 'b') == '../escape'
                if keep:
                    assert not (output / 'sub/.rip').exists()
                else:
                    assert (output / 'sub/.rip/generated').read_bytes() == b'hidden'
    print('PASS  diagnostics, cleanup, link policy and exclusions on SSH and TLS push and pull', flush=True)

    # Limit only the disposable receiver process. Force the data socket to
    # close mid-stream while the SSH control session returns the real cause.
    script = root / 'run'
    original = script.read_text()
    try:
        executable(script, original.replace('exec /bin/sh', 'trap "" XFSZ\nulimit -f 64\nexec /bin/sh'))
        for mode, width in [('direct', 'auto'), ('ssh', 1), ('ssh', 4)]:
            log = run(root, 'local/file', '127.0.0.1:limit', width, ok=False, transport=mode)
            assert 'remote receiver' in log and 'limit' in log and 'os error 27' in log and 'Broken pipe' not in log, log
            assert not (home / 'limit').exists()
            clean(root)
    finally:
        script.write_text(original)
    print('PASS  receiver sends filesystem errors over SSH after mid-stream failure', flush=True)

    helper.unlink()
    helper.write_text('unrelated')
    run(root, 'loop:empty', 'not-installed', ok=False)
    assert helper.read_text() == 'unrelated'
    helper.unlink()
    executable(helper, 'echo "whisk 0.0.1"\n')
    run(root, 'loop:empty', 'upgrade')
    assert filecmp.cmp(BIN, helper, shallow=False)
    # A pinned PairSync copy must leave an unrelated standalone command intact.
    helper.unlink()
    helper.write_text('standalone')
    version = sp.check_output([BIN, '--version'], text=True).split()[1]
    peer = home / '.local/lib/pairsync' / version / 'whisk'
    engine_id = f'pairsync/{version}/engine-14'
    assert sp.check_output([BIN, '--whisk-protocol'], text=True) == 'WHISK-8\n'
    assert sp.check_output([BIN, '--whisk-engine-protocol'], text=True) == engine_id + '\n'
    engine = home / '.local/lib' / engine_id / 'whisk'
    # Pinned copies must leave other bundled clients and the engine isolated.
    pinned = home / '.local/lib/pairsync/0.3.0'
    protected = (pinned / 'whisk', pinned / 'private/whisk')
    for path in protected:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text('reserved for PairSync 0.15.3')
    engine.parent.mkdir(parents=True)
    engine.write_text('reserved for the reviewed engine')
    control = root / 'master'
    cmd = [root / 'ssh', '-S', control]
    sp.run([*cmd, '-M', '-Nf', '127.0.0.1'], check=True, timeout=10)
    try:
        options = ['--ssh-control', control]
        run(root, 'local/file', '127.0.0.1:pinned', transport='direct', options=options)
        assert filecmp.cmp(BIN, peer, shallow=False)
        stamp = peer.stat().st_ino
        run(root, '127.0.0.1:pinned', 'returned', transport='direct', options=options)
        assert filecmp.cmp(fixture / 'file', root / 'returned', shallow=False)
        assert peer.stat().st_ino == stamp and helper.read_text() == 'standalone'
        # Count the restored selection independently, including hard-link
        # aliases in logical bytes but only once in the transferred bytes.
        env = dict(os.environ, PATH=f'{root}:' + os.environ['PATH'], WHISK_TRANSPORT='direct')
        for source, dest, batch in [('local', '127.0.0.1:staged', home / 'staged'),
                                    ('127.0.0.1:staged', 'pulled', root / 'pulled')]:
            args = [BIN, '--json', *options, '--files-from0', '--', source, dest]
            events = sp.check_output(args, input=b'sub\0file\0', cwd=root, env=env, timeout=30)
            events = [json.loads(line) for line in events.splitlines()]
            assert events[0]['event'] == 'route' and events[0]['transport'] == 'direct'
            complete = events[-1]
            assert complete['event'] == 'complete'
            paths = list(batch.rglob('*'))
            files = [p for p in paths if not p.is_symlink() and p.is_file()]
            sizes = {p.stat().st_ino: p.stat().st_size for p in files}
            logical = sum(p.stat().st_size for p in files)
            extras = list((fixture / 'sub').glob('f*'))
            extra_bytes = sum(p.stat().st_size for p in extras)
            assert len(paths) + 1 == complete['entries'] == 6 + len(extras)
            assert len(files) == 2 + len(extras)
            assert sum(sizes.values()) == complete['bytes'] == (fixture / 'file').stat().st_size + extra_bytes
            assert logical == complete['bytes'] + (fixture / 'file').stat().st_size
            assert sorted(os.listdir(batch)) == ['file', 'sub']
            assert (batch / 'sub/empty').is_dir()
            assert os.readlink(batch / 'sub/link') == '../file'
            for extra in extras:
                assert filecmp.cmp(extra, batch / 'sub' / extra.name, shallow=False)
            assert (batch / 'file').samefile(batch / 'sub/hard')
            assert filecmp.cmp(fixture / 'file', batch / 'file', shallow=False)
            assert filecmp.cmp(BIN, peer, shallow=False)
            assert engine.read_text() == 'reserved for the reviewed engine'
        assert peer.stat().st_ino == stamp and helper.read_text() == 'standalone'
        for path in protected:
            assert path.read_text() == 'reserved for PairSync 0.15.3'
    finally:
        sp.run([*cmd, '-O', 'exit', '127.0.0.1'], check=True, timeout=10)
    print('PASS  pinned push and pull reuse an isolated PairSync helper', flush=True)

    helper.unlink()
    # Preserve a managed link. Refresh a private protocol 7 sender.
    old = root / 'managed'
    executable(old, f'''case "$1" in
        --version) echo "whisk 0.2.0";;
        *) exec "{BIN}" "$@";;
    esac
    ''')
    helper.symlink_to(old)
    run(root, 'loop:empty', 'linked')
    assert helper.is_symlink() and helper.samefile(old)
    helper.unlink()
    for version in ('0.2.0', '0.2.1', '0.2.2'):
        helper.write_text(old.read_text().replace('0.2.0', version).replace(
            'case "$1" in', 'case "$1" in --whisk-protocol) echo WHISK-7;;'))
        helper.chmod(0o700)
        run(root, 'loop:empty', 'refreshed-' + version)
        assert filecmp.cmp(BIN, helper, shallow=False)
        helper.unlink()
    run(root, 'loop:empty', 'fresh')
    assert filecmp.cmp(BIN, helper, shallow=False)
    (root / 'known').write_text('')
    run(root, 'local/file', 'loop:untrusted', ok=False)
    assert not (home / 'untrusted').exists()
    clean(root)
    print('PASS  helper protection, upgrade, fresh pull and host key rejection', flush=True)


def limited(root):
    (root / 'src').write_bytes(os.urandom(2 * 1024 * 1024 + 5))
    for src, dst in [('src', 'loop:copy'), ('loop:copy', 'back')]:
        log = run(root, src, dst, 4, expect=1)
        assert 'unavailable' in log, log
    assert filecmp.cmp(root / 'src', root / 'back', shallow=False)
    clean(root)
    print('PASS  server session limit falls back to a single channel', flush=True)


if __name__ == '__main__':
    for sessions, test in [(10, check), (2, limited)]:
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            root = Path(tmp)
            with server(root, sessions):
                test(root)
