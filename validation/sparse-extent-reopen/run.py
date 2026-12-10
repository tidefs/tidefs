#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify live and retained sparse extents after Linux FUSE owner loss."""

import argparse
import errno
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
chunk = 128 << 10
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="49" * 32,
           TIDEFS_CONTENT_CHUNK_SIZE=str(chunk))
owner = None
files = 24
file_bytes = 6 * chunk + 315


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
        owner = sp.Popen([cli, "pool", "import", pool, "--foreground",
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


def seek_exact(fd, path, start, whence, want):
    sentinel = 7
    assert os.lseek(fd, sentinel, os.SEEK_SET) == sentinel
    try:
        got = os.lseek(fd, start, whence)
    except OSError as error:
        assert want is None and error.errno == errno.ENXIO, (path, start, whence, error)
        assert os.lseek(fd, 0, os.SEEK_CUR) == sentinel, (path, start, whence)
    else:
        assert got == want, (path, start, whence, got, want)
        assert os.lseek(fd, 0, os.SEEK_CUR) == want, (path, start, whence)


def check_seek(path, filled):
    with path.open("rb") as f:
        fd = f.fileno()
        seek_exact(fd, path, chunk - 1, os.SEEK_HOLE, 2 * chunk)
        seek_exact(fd, path, 2 * chunk, os.SEEK_HOLE, 2 * chunk)
        seek_exact(fd, path, 2 * chunk, os.SEEK_DATA, 4 * chunk)
        seek_exact(fd, path, 4 * chunk, os.SEEK_HOLE, (6 if filled else 5) * chunk)
        seek_exact(fd, path, 5 * chunk, os.SEEK_DATA, 5 * chunk if filled else None)
        seek_exact(fd, path, 6 * chunk, os.SEEK_HOLE, 6 * chunk)
        seek_exact(fd, path, 6 * chunk, os.SEEK_DATA, None)
        seek_exact(fd, path, file_bytes, os.SEEK_DATA, None)
        seek_exact(fd, path, file_bytes, os.SEEK_HOLE, None)


def check_live(paths, inode_ids):
    for i, path in enumerate(paths):
        stat = path.stat()
        assert stat.st_ino == inode_ids[i] and stat.st_size == file_bytes, (path, stat)
        assert stat.st_blocks * 512 < file_bytes, (path, stat)
        assert path.read_bytes() == expected(i, 1), path
        check_seek(path, filled=True)


root = mountpoint / "fragments"
paths = [root / f"file-{i:02}" for i in range(files)]
try:
    ctl("pool", "create", pool, "--file-devices", "--no-mount", "--devices", member)
    mount("write")
    root.mkdir()
    for i, path in enumerate(paths):
        mutate(i, 0, path)
        check_seek(path, filled=False)
    sync_directory(root)
    sync_directory(mountpoint)
    saved = f"{pool}@before"
    ctl("snapshot", "create", saved)
    # A mount default must not reassign the offsets of committed chunk references.
    export()
    env["TIDEFS_CONTENT_CHUNK_SIZE"] = "4096"
    mount("edit")
    for i, path in enumerate(paths):
        assert path.read_bytes() == expected(i, 0), path
        check_seek(path, filled=False)
    for i, path in enumerate(paths):
        mutate(i, 1, path)
        check_seek(path, filled=True)
    inode_ids = [path.stat().st_ino for path in paths]
    only_live = root / "created-after-snapshot"
    with only_live.open("xb") as f:
        f.write(b"this name must disappear after rollback")
        f.flush()
        os.fsync(f.fileno())
    sync_directory(root)
    sync_directory(mountpoint)
    owner.kill()
    assert owner.wait(timeout=10) == -signal.SIGKILL
    owner = None
    unmount()

    mount("recover")
    check_live(paths, inode_ids)
    assert only_live.read_bytes() == b"this name must disappear after rollback"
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
    report = ctl("snapshot", "rollback", saved, "--devices", str(member))
    assert "rolled back to snapshot" in report.lower(), report
    print(report.strip(), flush=True)
    mount("rollback-first", "--read-only")
    assert set(root.iterdir()) == set(paths) and not only_live.exists()
    for i, path in enumerate(paths):
        assert path.stat().st_ino == inode_ids[i]
        assert path.read_bytes() == expected(i, 0), path
        check_seek(path, filled=False)
    assert json.loads(ctl("snapshot", "scrub", saved, "--json")) == retained
    export()
    mount("rollback-second")
    assert set(root.iterdir()) == set(paths)
    for i, path in enumerate(paths):
        assert path.read_bytes() == expected(i, 0), path
    export()
    print("OFFLINE-RESTORE-ACKNOWLEDGED-SPARSE-FILES-EXACT", flush=True)
    print(f"verified live and retained bytes for {files} sparse files after SIGKILL and export/reopen",
          flush=True)
    print(f"verified sparse seeks on {files} live files before and after recovery", flush=True)
finally:
    if owner is not None:
        if owner.poll() is None:
            owner.kill()
        owner.wait(timeout=10)
    unmount()
