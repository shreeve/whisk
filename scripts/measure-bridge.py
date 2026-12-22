#!/usr/bin/env python3
"""Disposable Thunderbolt tests, including setup and acknowledgment."""
import argparse
import hashlib
import ipaddress
import ctypes
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import statistics
import subprocess as sp
import tempfile
import time


def dense_inventory(source, names, size):
    rows = []
    for name in names:
        info = (source / name).lstat()
        assert stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_size == size
        rows.append(f"{name} {info.st_size} {info.st_mode} {info.st_mtime_ns}")
    return rows


def check_dense_inventory(remote, destination, stream, expected):
    inventory = """
    Dir.chdir(ARGV.fetch(0))
    if ARGV.fetch(1) == "1"
      abort unless Dir.children(".") == ["dense"] && File.lstat("dense").directory?
      Dir.chdir("dense")
    end
    Dir.children(".").sort.each do |name|
      abort unless /\\Afile[0-9]{4}\\z/.match?(name)
      s = File.lstat(name)
      abort name unless s.file? && s.nlink == 1
      puts [name, s.size, s.mode, s.mtime.to_i * 1_000_000_000 + s.mtime.nsec].join(" ")
    end
    """
    actual = remote(shlex.join(["/usr/bin/ruby", "--disable-gems", "-e", inventory,
                                destination, str(int(stream))])).splitlines()
    assert actual == expected, "dense receiver inventory or metadata mismatch"


def main(host, sustained=False, engine=False, small=False, mixed=False, rounds=3, connected_only=False,
         compare=False, small_count=2048, comparisons=1, mixed_clone_push=False, dense_clone_push=False,
         stream=False):
    if not __debug__ or not re.fullmatch(r'[a-zA-Z0-9_][a-zA-Z0-9_@.+-]+', host):
        raise ValueError("expected a trusted SSH host with assertions enabled")
    binary = Path(os.getenv("WHISK_BIN", Path(__file__).resolve().parents[1] / "target/release/whisk"))
    ssh = ["ssh", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes", "-oConnectTimeout=8"]
    if dense_clone_push and not engine:
        raise ValueError("--400gb-clone-push requires --engine")
    sustained = sustained or dense_clone_push
    size = 400_000_000_000 if sustained else 6 * 1024**3
    if small:
        size = small_count * 4096
    mixed = mixed or mixed_clone_push
    if stream and not (engine and (dense_clone_push or mixed)):
        raise ValueError("--stream requires --engine and a mixed or --400gb-clone-push fixture")
    if mixed:
        if not engine:
            raise ValueError("--mixed requires --engine")
        size = 4_000_000_000
    if small_count != 2048 and not (small and engine):
        raise ValueError("--small-count requires --engine --small")
    if comparisons != 1 and not compare:
        raise ValueError("--comparisons requires --compare")
    if compare and not (engine and (small or mixed)):
        raise ValueError("--compare requires --engine and either --small or --mixed")
    if engine:
        ssh.append("-4")
        build = sp.check_output(["cargo","test","--locked","--release","--test","bridge_engine",
                                 "--no-run","--message-format=json-render-diagnostics"],cwd=Path(__file__).resolve().parents[1],text=True)
        harness = next(event["executable"] for event in map(json.loads,build.splitlines())
                       if event.get("target",{}).get("name") == "bridge_engine" and event.get("executable"))
    ports = sp.check_output(["networksetup", "-listallhardwareports"], text=True)
    bridge = re.search(r'Hardware Port: Thunderbolt Bridge\nDevice: (bridge\d+)', ports)[1]

    def counters():
        fields = sp.check_output(["netstat", "-ibnI", bridge], text=True).splitlines()[1].split()
        return int(fields[6]), int(fields[9])

    with tempfile.TemporaryDirectory(prefix="wbench-", dir="/private/tmp") as tmp:
        root = Path(tmp)
        control = root / "ctl"
        if dense_clone_push:
            # A 1 GB working set plus private tails and filesystem overhead.
            assert shutil.disk_usage(root).free > 12_000_000_000
            print("400 GB warm upload: 2,000 files, five APFS seeds, distinct final blocks", flush=True)
        elif mixed_clone_push:
            # Explicitly separate this warm-source, upload-only trial. The
            # working set is 100 large files, 18,000 tiny files, and metadata.
            assert shutil.disk_usage(root).free > 2_500_000_000
            print("Mixed upload: APFS clones of 100 large files; 18,000 distinct tiny files")
        else:
            assert shutil.disk_usage(root).free > (8_000_000_000 if sustained else 2 * size) + 20_000_000_000
        sp.run([*ssh, "-S", control, "-M", "-Nf", host], check=True, timeout=20)

        def remote(cmd):
            return sp.check_output([*ssh, "-S", control, host, cmd], text=True, timeout=600 if sustained else 100).strip()

        folder = None
        try:
            scratch = remote("mktemp -d /private/tmp/whisk-throughput.XXXXXXXX")
            assert re.fullmatch(r'/private/tmp/whisk-throughput\.[A-Za-z0-9]{8}', scratch)
            folder = scratch
            if engine:
                peer = str(ipaddress.IPv4Address(remote("ipconfig getifaddr bridge0")))
                login = str(ipaddress.ip_address(remote('printf %s "$SSH_CONNECTION"').split()[2]))
                (root / "recovery").mkdir(mode=0o700)
                (root / "input").mkdir()
                remote(f"mkdir -m 700 {folder}/recovery")
                shutil.copy2(binary,root/"whisk")
                shutil.copy2(harness,root/"trial")
            assert int(remote(f"df -k {folder}").splitlines()[-1].split()[3]) * 1024 > size + (100_000_000_000 if sustained else 20_000_000_000)
            names = [f"file{i:04}" for i in range(small_count if small else 200 if sustained else 4)]
            if dense_clone_push:
                names = [f"file{i:04}" for i in range(2000)]
                prefixes = []
            if mixed:
                # One percent of the 400 GB mixed workload, with every tenth
                # file large. Each file gets independent reproducible bytes.
                names = [f"mixed/g{i // 100:03}/f{i % 100:02}" for i in range(20_000)]
                (root / "mixed").mkdir()
                for i in range(200):
                    (root / "mixed" / f"g{i:03}").mkdir()
            expected = []
            if mixed_clone_push or sustained:
                clone = ctypes.CDLL(None, use_errno=True).clonefile
                clone.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]
            for i, name in enumerate(names):
                if dense_clone_push:
                    assert shutil.disk_usage(root).free > 10_000_000_000
                    prefix = size // len(names) - 4096
                    seed = i % 5
                    if i < 5:
                        digest = hashlib.sha256()
                        with (root / name).open("xb") as out:
                            for pos in range(0, prefix, 1_000_000):
                                block = os.urandom(min(1_000_000, prefix - pos))
                                assert out.write(block) == len(block)
                                digest.update(block)
                        prefixes.append(digest)
                    else:
                        assert clone(os.fsencode(root / names[seed]), os.fsencode(root / name), 0) == 0, ctypes.get_errno()
                    tail = i.to_bytes(8, "big") * 512
                    with (root / name).open("r+b") as out:
                        out.seek(prefix)
                        assert out.write(tail) == len(tail)
                    digest = prefixes[seed].copy()
                    digest.update(tail)
                    expected.append(digest.hexdigest())
                    continue
                if mixed_clone_push and i % 1000 == 0:
                    assert shutil.disk_usage(root).free > 2_000_000_000
                if mixed_clone_push and i >= 1000 and i % 10 == 9:
                    assert clone(os.fsencode(root / names[i % 1000]), os.fsencode(root / name), 0) == 0, ctypes.get_errno()
                    expected.append(expected[i % 1000])
                    continue
                if mixed:
                    length = 1_963_136 if i % 10 == 9 else 4096
                    data = hashlib.shake_256(f"whisk-mixed-1:{i}".encode()).digest(length)
                    assert (root / name).write_bytes(data) == length
                    expected.append(hashlib.sha256(data).hexdigest())
                    continue
                if sustained and i >= 4:
                    assert clone(os.fsencode(root / names[i % 4]), os.fsencode(root / name), 0) == 0, ctypes.get_errno()
                    expected.append(expected[i % 4])
                    continue
                block = os.urandom(4096 if small else 1 << 20)
                digest = hashlib.sha256()
                with (root / name).open("wb") as out:
                    remaining = size // len(names)
                    while remaining:
                        chunk = block[:remaining]
                        out.write(chunk)
                        digest.update(chunk)
                        remaining -= len(chunk)
                expected.append(digest.hexdigest())
            assert len({(root / n).stat().st_ino for n in names}) == len(names)
            assert sum((root / n).stat().st_size for n in names) == size
            if dense_clone_push:
                assert len(set(expected)) == len(names)
                assert shutil.disk_usage(root).free > 10_000_000_000
            if engine:
                source = root / "input"
                if stream and dense_clone_push:
                    source /= "dense"
                    source.mkdir()
                for n in (["mixed"] if mixed else names):
                    (root / n).rename(source / n)
                if sustained:
                    inventory = dense_inventory(source, names, size // len(names))

            def trial(connected, push):
                opts = ["--ssh-control", control] if connected else []
                if push:
                    remote(f"mkdir {folder}/dest")
                    paths = [*(root / n for n in names), f"{host}:{folder}/dest/"]
                else:
                    (root / "back").mkdir()
                    paths = [*(f"{host}:{folder}/dest/{n}" for n in names), str(root / "back") + "/"]
                before = counters()
                start = time.monotonic()
                label = "review" if engine else "route"
                if engine:
                    env = dict(os.environ,BENCH_LOCAL=tmp,BENCH_REMOTE=folder,BENCH_BRIDGE=peer,
                               BENCH_HOST=login if connected else host,BENCH_HELPER=str(root/"whisk"),
                               BENCH_DIRECTION="push" if push else "pull",BENCH_SIZE=str(size),BENCH_COUNT=str(len(names)),
                               BENCH_MIXED=str(int(mixed)), BENCH_STREAM=str(int(stream)))
                    env.pop("BENCH_CONTROL",None)
                    env.pop("BENCH_COMPARE",None)
                    if connected:
                        env["BENCH_CONTROL"] = str(control)
                    log = sp.check_output([root/"trial","--ignored","--nocapture"],env=env,
                                          text=True,stdin=sp.DEVNULL,timeout=450 if sustained else 90)
                    route = float(re.search(r'review=([0-9.]+)',log)[1])
                else:
                    with sp.Popen([binary, "--json", *opts, "--", *paths], stdout=sp.PIPE,
                                  text=True, stdin=sp.DEVNULL) as job:
                        route = None
                        for line in job.stdout:
                            event = json.loads(line)
                            if event["event"] == "route":
                                assert event["transport"] == "thunderbolt", event
                                route = time.monotonic() - start
                        assert job.wait(timeout=90) == 0 and event["event"] == "complete" and route is not None
                elapsed = time.monotonic() - start
                assert counters()[int(push)] - before[int(push)] >= size
                check = time.monotonic()
                if mixed:
                    check_tree = """
                    Dir.chdir(ARGV.fetch(0))
                    abort unless Dir.children(".") == ["mixed"] && File.lstat("mixed").directory?
                    abort unless Dir.children("mixed").size == 200
                    200.times do |g|
                      dir = "mixed/g%03d" % g
                      abort dir unless File.lstat(dir).directory? && Dir.children(dir).size == 100
                      100.times do |n|
                        path = "%s/f%02d" % [dir,n]
                        s = File.lstat(path)
                        abort path unless s.file? && s.nlink == 1 && s.size == (n % 10 == 9 ? 1963136 : 4096)
                        puts Digest::SHA256.file(path).hexdigest
                      end
                    end
                    """
                    verify = ["/usr/bin/ruby", "--disable-gems", "-rdigest/sha2", "-e", check_tree]
                    if push:
                        hashes = remote(shlex.join([*verify, f"{folder}/dest"]))
                    else:
                        hashes = sp.check_output([*verify, root / "back"], text=True, timeout=100)
                    assert hashes.splitlines() == expected
                elif push:
                    destination = f"{folder}/dest"
                    if engine and sustained:
                        check_dense_inventory(remote, destination, stream, inventory)
                        if stream:
                            destination += "/dense"
                    hashes = remote(f"cd {destination} && /usr/bin/openssl dgst -sha256 file????").splitlines()
                    assert [h.split()[-1] for h in hashes] == expected
                else:
                    for n, wanted in zip(names, expected):
                        digest = hashlib.sha256()
                        with (root / "back" / n).open("rb") as inp:
                            for chunk in iter(lambda: inp.read(1 << 20), b''):
                                digest.update(chunk)
                        assert digest.hexdigest() == wanted
                detail = f"{label}={route:.4f}s " if route is not None else ""
                if engine:
                    detail += " ".join(f"{phase}={at}s" for phase, at in
                                       re.findall(r"phase=(\w+) at=([0-9.]+)",log)) + " "
                print("connected" if connected else "fresh", "push" if push else "pull",
                      f"{size/elapsed/1e9:.3f} GB/s total={elapsed:.4f}s {detail}check={time.monotonic()-check:.3f}s", flush=True)
                if compare:
                    env["BENCH_COMPARE"] = str(comparisons)
                    log = sp.check_output([root/"trial","--ignored","--nocapture"],env=env,
                                          text=True,stdin=sp.DEVNULL,timeout=90)
                    print(*re.findall(r"quick=\w+ compare=[0-9.]+",log),flush=True)
                return size/elapsed/1e9

            if sustained:
                trial(True, True)
                return
            sessions = [True] if connected_only else [False, True]
            directions = [True] if mixed_clone_push else [True, False]
            samples = {(c,p): [] for c in sessions for p in directions}
            for i in range(rounds):
                for connected in (sessions if i % 2 == 0 else reversed(sessions)):
                    for push in directions:
                        samples[connected, push].append(trial(connected, push))
                    if not mixed_clone_push:
                        shutil.rmtree(root / "back")
                    remote(f"rm -r {folder}/dest")
            for key, values in samples.items():
                print(f"connected={key[0]} push={key[1]} median={statistics.median(values):.3f} GB/s")
        finally:
            try:
                if folder:
                    remote("rm -r " + folder)
            finally:
                sp.run([*ssh, "-S", control, "-O", "exit", host], check=True, timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("host")
    parser.add_argument("--engine",action="store_true")
    parser.add_argument("--stream", action="store_true",
                        help="stream one selected folder on mixed and 400 GB clone-backed runs")
    parser.add_argument("--connected-only",action="store_true")
    parser.add_argument("--compare",action="store_true")
    parser.add_argument("--comparisons",type=int,choices=range(1,11),default=1)
    parser.add_argument("--small-count",type=int,choices=[2048,4096,8192],default=2048)
    parser.add_argument("--rounds",type=int,choices=range(1,11),default=3)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--400gb-push",dest="sustained",action="store_true")
    group.add_argument("--400gb-clone-push", dest="dense_clone_push", action="store_true",
                       help="reviewed warm upload of 2,000 distinct 200 MB files sharing five APFS seeds")
    group.add_argument("--small",action="store_true")
    group.add_argument("--mixed",action="store_true")
    group.add_argument("--mixed-clone-push", action="store_true",
                       help="upload only, using 100 distinct large files and 1,900 APFS clones")
    main(**vars(parser.parse_args()))
