#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify live and retained sparse extents after Linux FUSE owner loss."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("cli", type=Path, help="installed tidefsctl")
parser.add_argument("scratch", type=Path, help="existing private scratch directory")
args = parser.parse_args()
cli = args.cli.resolve(strict=True)
work = Path(tempfile.mkdtemp(prefix="sparse-extent-reopen-", dir=args.scratch.resolve(strict=True)))
print("fixture:", work, flush=True)
member = work / "member.img"
mountpoint = work / "mnt"
mountpoint.mkdir()
with member.open("xb") as image:
    image.truncate(128 << 20)
pool = "extent" + secrets.token_hex(5)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="49" * 32)
owner = None
files = 24
file_bytes = 12 * 65536 + 315


def ctl(*argv):
    p = sp.run([cli, *argv], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, p
    return p.stdout


def mounted():
    p = sp.run(["findmnt", "-rn", "-o", "FSTYPE", "-M", mountpoint],
               capture_output=True, text=True, timeout=5)
    return p.stdout.strip() == "fuse"


def mount(phase, *opts):
    global owner
    assert owner is None and not mounted()
    log = work / f"{phase}.log"
    with log.open("xb") as f:
        owner = sp.Popen([cli, "pool", "mount", pool, mountpoint, *opts, "--devices", member],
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


def unmount():
    if mounted():
        sp.run(["fusermount3", "-u", mountpoint], check=True, timeout=8)
    assert not mounted()


def export():
    global owner
    ctl("pool", "export", pool)
    assert owner.wait(timeout=10) == 0 and not mounted()
    owner = None


def sync_directory(path):
    fd = os.open(path, os.O_DIRECTORY | os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def block(index, phase, offset):
    return hashlib.shake_256(f"{index}:{phase}:{offset}".encode()).digest(4096)


def mutate(index, phase, path):
    offsets = (4096, 3 * 65536 + 8192, 8 * 65536) if phase == 0 else (3 * 65536 + 8192, 10 * 65536)
    with path.open("xb" if phase == 0 else "r+b") as f:
        if phase == 0:
            f.truncate(file_bytes)
        for offset in offsets:
            assert os.pwrite(f.fileno(), block(index, phase, offset), offset) == 4096
        os.fsync(f.fileno())


def expected(index, phase):
    data = bytearray(file_bytes)
    for offset in (4096, 3 * 65536 + 8192, 8 * 65536):
        data[offset:offset + 4096] = block(index, 0, offset)
    if phase == 1:
        for offset in (3 * 65536 + 8192, 10 * 65536):
            data[offset:offset + 4096] = block(index, 1, offset)
    return data


def check_live(paths, inode_ids):
    for i, path in enumerate(paths):
        stat = path.stat()
        assert stat.st_ino == inode_ids[i] and stat.st_size == file_bytes, (path, stat)
        assert stat.st_blocks * 512 < file_bytes, (path, stat)
        assert path.read_bytes() == expected(i, 1), path


root = mountpoint / "fragments"
paths = [root / f"file-{i:02}" for i in range(files)]
try:
    ctl("pool", "create", pool, "--file-devices", "--no-mount", "--devices", member)
    mount("write")
    root.mkdir()
    for i, path in enumerate(paths):
        mutate(i, 0, path)
    sync_directory(root)
    sync_directory(mountpoint)
    saved = f"{pool}@before"
    ctl("snapshot", "create", saved)
    for i, path in enumerate(paths):
        mutate(i, 1, path)
    inode_ids = [path.stat().st_ino for path in paths]
    sync_directory(root)
    sync_directory(mountpoint)
    owner.kill()
    assert owner.wait(timeout=10) == -signal.SIGKILL
    owner = None
    unmount()

    mount("recover")
    check_live(paths, inode_ids)
    assert json.loads(ctl("pool", "scrub", pool, "--json"))["pass"] is True
    retained = json.loads(ctl("snapshot", "scrub", saved, "--json"))
    assert retained["snapshot"] == saved and retained["pass"] is True
    for i, path in enumerate(paths):
        extracted = work / "extracted"
        ctl("snapshot", "extract", saved, str(path.relative_to(mountpoint)), "-o", extracted)
        assert extracted.read_bytes() == expected(i, 0), path
        extracted.unlink()
    export()

    mount("reopen", "--read-only")
    check_live(paths, inode_ids)
    assert json.loads(ctl("snapshot", "scrub", saved, "--json")) == retained
    export()
    print(f"verified live and retained bytes for {files} sparse files after SIGKILL and export/reopen",
          flush=True)
finally:
    if owner is not None:
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=10)
    unmount()
