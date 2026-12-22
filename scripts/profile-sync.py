#!/usr/bin/env python3
"""Isolated local or loopback SSH trials. Run through Ripsaw in the Whisk checkout."""
import argparse
import contextlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from ssh_fixture import server


@contextlib.contextmanager
def login(root, route):
    if route == 'local':
        yield {}
        return
    with server(root):
        control = root / 'master'
        cmd = [root / 'ssh', '-S', control]
        subprocess.run([*cmd, '-M', '-Nf', '127.0.0.1'], check=True, timeout=10)
        try:
            yield dict(PATH=f'{root}:' + os.environ['PATH'], PROFILE_CONTROL=str(control))
        finally:
            if control.exists():
                subprocess.run([*cmd, '-O', 'exit', '127.0.0.1'], timeout=10)


def build(directory):
    directory.mkdir()
    # Cargo also emits the CLI and helper when it builds an integration
    # test. Never swap a profiled binary into a concurrent release check.
    target = Path(os.environ.get('CARGO_TARGET_DIR', 'target')) / 'profile-sync'
    messages = subprocess.check_output([
        'cargo', 'test', '--release', '--locked', '--features', 'profile-sync',
        '--target-dir', target,
        '--test', 'profile_sync', '--no-run', '--message-format=json-render-diagnostics',
    ], text=True)
    for line in messages.splitlines():
        msg = json.loads(line)
        if msg.get('executable') and msg['target']['name'] in ('profile_sync', 'whisk-engine'):
            shutil.copy2(msg['executable'], directory / msg['target']['name'])
    for name in ('profile_sync', 'whisk-engine'):
        if not (directory / name).is_file():
            raise RuntimeError(f'missing {name}')


@contextlib.contextmanager
def fixture(binary, args):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        with login(root, args.route) as login_env:
            helper = binary / 'whisk-engine'
            if args.warm_helper:
                protocol = subprocess.check_output([helper, '--whisk-engine-protocol'], text=True).strip()
                parts = protocol.split('/')
                if len(parts) != 3 or parts[0] != 'pairsync' or not parts[2].startswith('engine-') \
                        or any(p in ('', '.', '..') for p in parts):
                    raise RuntimeError('invalid helper protocol')
                installed = root / 'remote' / '.local' / 'lib' / protocol / 'whisk'
                installed.parent.mkdir(parents=True)
                shutil.copy2(helper, installed)
                if subprocess.check_output([installed, '--whisk-engine-protocol'], text=True).strip() != protocol:
                    raise RuntimeError('installed helper protocol mismatch')
            yield root, login_env


def trial(binary, args, case, label, pair, shared):
    # Different builds always get separate HOME, master, and helper.
    with (contextlib.nullcontext(shared) if shared else fixture(binary, args)) as (root, login_env):
        env = dict(os.environ, **login_env, PROFILE_CASE=case, PROFILE_ROUTE=args.route,
                   PROFILE_TEMP=str(root), PROFILE_COUNT=str(args.count),
                   PROFILE_HELPER=str(binary / 'whisk-engine'), PROFILE_VERIFY=str(int(args.verify)),
                   PROFILE_STREAM=str(int(args.stream and label == 'candidate')))
        if label == 'copy':
            env['PROFILE_COPY'] = '1'
        if label == 'rsync':
            env['PROFILE_RSYNC'] = '1'
        output = subprocess.check_output([binary / 'profile_sync', '--ignored', '--exact',
                                          'measure', '--nocapture'], env=env, text=True)
        result, = [json.loads(line[8:]) for line in output.splitlines() if line.startswith('PROFILE ')]
        result.update(build=label, pair=pair, verify=args.verify, warm_helper=args.warm_helper,
                      reuse_login=args.reuse_login)
        print(json.dumps(result, sort_keys=True), flush=True)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('--save-build', type=Path, help='build into a new directory and exit')
    cli.add_argument('--baseline', type=Path, help='alternate against a saved build')
    cli.add_argument('--candidate', type=Path, help='use a saved candidate')
    cli.add_argument('--route', choices=['local', 'pull', 'push'], default='local')
    cli.add_argument('--case', nargs='+', choices=['small', 'wide', 'multi', 'mixed', 'repeat', 'folders',
                                                     'incremental', 'mirror', 'backup', 'unchanged', 'deep', 'adjacent-update',
                                                     'adjacent-mirror'], default=['small'])
    cli.add_argument('--warm-helper', action='store_true',
                     help='install and check the matching loopback peer before starting the clock')
    cli.add_argument('--verify', action='store_true')
    cli.add_argument('--stream', action='store_true',
                     help='alternate single-folder Copy with and without streaming in the same build')
    cli.add_argument('--reuse-login', action='store_true',
                     help='keep one pinned loopback login across same-build warm streaming trials')
    cli.add_argument('--rsync', action='store_true', help='also time rsync -a on the same local folders')
    cli.add_argument('--copy', action='store_true', help='time a plain one-pass Copy instead of a sync')
    cli.add_argument('--count', type=int, default=2048)
    cli.add_argument('--pairs', type=int, default=1)
    args = cli.parse_args()
    if args.warm_helper and args.route == 'local':
        cli.error('--warm-helper requires a loopback push or pull')
    if args.reuse_login and not (args.stream and args.warm_helper):
        cli.error('--reuse-login requires --stream and --warm-helper')
    if args.stream and (args.baseline or not set(args.case) <= {'small','folders','mixed','wide'}):
        cli.error('--stream requires single-root Copy cases and supplies its own baseline')
    if args.rsync and args.route != 'local':
        cli.error('--rsync requires the local route')
    if args.save_build:
        build(args.save_build.resolve())
        return
    if args.count < 4 or args.pairs < 1:
        cli.error('require at least four files and one trial')
    with tempfile.TemporaryDirectory() as tmp:
        candidate = args.candidate or Path(tmp) / 'build'
        if not args.candidate:
            build(candidate)
        builds = [(candidate.resolve(), 'copy' if args.copy else 'candidate')]
        if args.stream:
            builds.insert(0, (candidate.resolve(), 'baseline'))
        if args.baseline:
            builds.insert(0, (args.baseline.resolve(), 'baseline'))
        if args.rsync:
            builds.append((candidate.resolve(), 'rsync'))
        with (fixture(candidate.resolve(), args) if args.reuse_login else contextlib.nullcontext()) as shared:
            for case in args.case:
                for pair in range(args.pairs):
                    for binary, label in builds[::(-1 if pair % 2 else 1)]:
                        estimate = args.count * (420_000 if case == 'mixed' else 16_384)
                        if shutil.disk_usage(tmp).free < estimate + 1_000_000_000:
                            raise RuntimeError('insufficient disposable storage with 1 GB reserve')
                        trial(binary, args, case, label, pair, shared)


if __name__ == '__main__':
    main()
