#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure FUSE inode attribute lookup after warming the resident ARC."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import secrets
import statistics
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("scratch", type=Path, help="existing private scratch directory")
parser.add_argument("clis", nargs="+", type=Path, help="installed CLIs, baseline first")
parser.add_argument("--rounds", type=int, default=3)
parser.add_argument("--passes", type=int, default=12)
parser.add_argument("--owner-cpu", type=int, help="pin the mount owner with taskset")
args = parser.parse_args()
assert args.rounds > 0 and args.passes > 0
clis = [p.resolve(strict=True) for p in args.clis]
work = Path(tempfile.mkdtemp(prefix="inode-arc-", dir=args.scratch.resolve(strict=True)))
print("fixture:", work, flush=True)
member = work / "member.img"
mountpoint = work / "mnt"
mountpoint.mkdir()
with member.open("xb") as image:
    image.truncate(128 << 20)
pool = "arc" + secrets.token_hex(5)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="37" * 32)
owner = None


def ctl(cli, *argv):
    p = sp.run([cli, *argv], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, p
    return p.stdout


def mounted():
    p = sp.run(["findmnt", "-rn", "-o", "FSTYPE", "-M", mountpoint],
               capture_output=True, text=True, timeout=5)
    return p.stdout.strip() == "fuse"


def mount(cli, phase, *opts):
    global owner
    assert owner is None and not mounted()
    log = work / f"{phase}.log"
    prefix = [] if args.owner_cpu is None else ["taskset", "-c", str(args.owner_cpu)]
    with log.open("xb") as f:
        owner = sp.Popen([*prefix, cli, "pool", "import", pool, "--foreground",
                          "--mountpoint", mountpoint, *opts, "--devices", member],
                         env=env, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline and owner.poll() is None:
        if mounted():
            status = sp.run([cli, "device", "status", pool, "--json"],
                            capture_output=True, env=env, timeout=5)
            if status.returncode == 0:
                return
        time.sleep(0.03)
    raise AssertionError(log.read_text())


def export(cli):
    global owner
    ctl(cli, "pool", "export", pool)
    assert owner.wait(timeout=10) == 0 and not mounted()
    owner = None


def sync_directory(path):
    fd = os.open(path, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def measure(paths, expected):
    with ExitStack() as stack:
        fds = [stack.enter_context(path.open("rb", buffering=0)) for path in paths]
        for f, inode in zip(fds, expected):
            assert os.fstat(f.fileno()).st_ino == inode
        samples = []
        for _ in range(args.passes):
            start = time.perf_counter_ns()
            for f, inode in zip(fds, expected):
                assert os.fstat(f.fileno()).st_ino == inode
            samples.append((time.perf_counter_ns() - start) // len(fds))
        return samples


root = mountpoint / "files"
paths = [root / f"inode-{i:04}" for i in range(960)]
payload = b"durable inode-cache sentinel\n"
try:
    ctl(clis[0], "pool", "create", pool, "--file-devices", "--no-mount", "--devices", member)
    mount(clis[0], "fixture", "--coherency", "strict")
    root.mkdir()
    for path in paths:
        path.touch(exist_ok=False)
    with paths[0].open("r+b", buffering=0) as f:
        assert f.write(payload) == len(payload)
        os.fsync(f.fileno())
    alias = mountpoint / "sentinel"
    os.link(paths[0], alias)
    sync_directory(root)
    sync_directory(mountpoint)
    expected = [path.stat().st_ino for path in paths]
    assert len(set(expected)) == len(paths)
    export(clis[0])

    for run in range(args.rounds):
        order = range(len(clis))
        for idx in order if run % 2 == 0 else reversed(order):
            cli = clis[idx]
            for count in (32, len(paths)):
                mount(cli, f"getattr-{run}-{idx}-{count}", "--read-only", "--coherency", "strict")
                samples = measure(paths[:count], expected[:count])
                print(json.dumps({"run": run, "cli": cli.name, "count": count,
                                  "ns_per_fstat": samples, "median_ns": statistics.median(samples)}),
                      flush=True)
                assert alias.stat().st_ino == expected[0]
                assert paths[0].read_bytes() == alias.read_bytes() == payload
                export(cli)

    # Warm the inode through an open handle, then check setattr invalidation,
    # rename and removal while the file remains accessible by its hard link.
    cli = clis[-1]
    mount(cli, "mutation", "--coherency", "strict")
    with paths[0].open("rb", buffering=0) as f:
        before = os.fstat(f.fileno())
        assert before.st_ino == expected[0]
        paths[0].chmod(0o640)
        after = os.fstat(f.fileno())
        assert after.st_ino == before.st_ino and after.st_mode & 0o777 == 0o640
        renamed = root / "renamed"
        paths[0].rename(renamed)
        assert not paths[0].exists() and renamed.stat().st_ino == expected[0]
        renamed.unlink()
        assert os.fstat(f.fileno()).st_nlink == 1 and f.read() == payload
        os.fsync(f.fileno())
    sync_directory(root)
    sync_directory(mountpoint)
    export(cli)
    mount(cli, "reopen", "--read-only", "--coherency", "strict")
    assert not paths[0].exists() and not renamed.exists()
    assert alias.stat().st_ino == expected[0] and alias.stat().st_mode & 0o777 == 0o640
    assert alias.read_bytes() == payload
    export(cli)
finally:
    if owner is not None:
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=10)
    if mounted():
        sp.run(["fusermount3", "-u", mountpoint], check=True, timeout=8)
    assert not mounted()
