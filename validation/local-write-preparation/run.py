#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise complete-file preparation and disjoint FUSE progress."""
import argparse
import hashlib
import os
from pathlib import Path
import secrets
from select import select
import subprocess as sp
import sys
import tempfile
import time


CHILD = hashlib.shake_256(b"child complete dirty image").digest(384 << 10)
ROOT = hashlib.shake_256(b"root must cross its durability boundary").digest(4096)


def actor(kind, path):
    flags = os.O_WRONLY
    if kind == "child":
        flags |= os.O_CREAT | os.O_EXCL
    fd = os.open(path, flags, 0o600)
    if kind == "child":
        assert os.write(fd, CHILD) == len(CHILD)
    print("ready", flush=True)
    assert sys.stdin.buffer.read(1) == b"g"
    if kind == "root":
        assert os.pwrite(fd, ROOT, 0) == len(ROOT)
        os.fsync(fd)
    os.close(fd)
    print("done", flush=True)


def scenario(cli, work, mode):
    with tempfile.TemporaryDirectory(prefix="tidefs-preparation-", dir=work) as row:
        row = Path(row)
        mnt = row / "mnt"
        mnt.mkdir()
        name = "qaprep" + secrets.token_hex(4)
        member = row / "member"
        with member.open("xb") as f:
            f.truncate(256 << 20)
        gate = row / "release"
        os.mkfifo(gate, 0o600)
        release = os.open(gate, os.O_RDWR | os.O_NONBLOCK)
        env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)
        env.pop("TIDEFS_QA_PREP_CUT", None)
        env.pop("TIDEFS_CONTENT_CHUNK_SIZE", None)
        owner = child = root = None

        def ctl(*args):
            return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

        def ok(*args):
            result = ctl(*args)
            assert result.returncode == 0, (args, result.stderr, result.stdout)

        def mount(phase, instrument):
            with (row / f"{phase}.log").open("xb") as log:
                process = sp.Popen([cli, "pool", "mount", name, mnt, "--devices", member],
                                   env=dict(env, TIDEFS_QA_PREP_CUT=row) if instrument else env,
                                   stdout=log, stderr=sp.STDOUT)
            deadline = time.monotonic() + 15
            while process.poll() is None and time.monotonic() < deadline:
                if os.path.ismount(mnt) and ctl("pool", "status", name).returncode == 0:
                    return process
                time.sleep(.025)
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)
            raise AssertionError((phase, (row / f"{phase}.log").read_text()))

        def start(kind, path):
            return sp.Popen([sys.executable, __file__, "actor", kind, path],
                            stdin=sp.PIPE, stdout=sp.PIPE)

        def expect(process, token, timeout=8):
            assert select([process.stdout], [], [], timeout)[0], token
            assert process.stdout.readline() == token

        def go(process):
            process.stdin.write(b"g")
            process.stdin.flush()

        def fsync(path, flags):
            fd = os.open(path, flags)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)

        try:
            ok("pool", "create", name, "--file-devices", "--no-mount", "--devices", member)
            owner = mount("initial", mode != "plain")
            ok("dataset", "create", "filesystem", name + "/child")
            assert os.path.ismount(mnt / "child")
            child_path, root_path = mnt / "child" / "new", mnt / "root"
            root_path.write_bytes(b"." * len(ROOT))
            fsync(root_path, os.O_RDONLY)
            root = start("root", root_path)
            child = start("child", child_path)
            expect(root, b"ready\n")
            expect(child, b"ready\n")
            if mode != "plain":
                (row / "arm").touch(exist_ok=False)
                go(child)
                deadline = time.monotonic() + 8
                while not (row / "held").exists() and time.monotonic() < deadline:
                    assert not select([child.stdout], [], [], 0.01)[0], "close returned before encoder hold"
                assert (row / "held").exists(), "encoder did not enter the hold"
                go(root)
                completed = bool(select([root.stdout], [], [], 1.5)[0])
                if completed:
                    expect(root, b"done\n")
                assert not select([child.stdout], [], [], 0)[0], "held close already replied"
                os.write(release, b"g")
                expect(child, b"done\n")
                if not completed:
                    expect(root, b"done\n")
                print("root fsync completed during preparation" if completed else "root fsync waited for preparation")
                assert completed == (mode == "overlap")
            else:
                go(child)
                go(root)
                expect(child, b"done\n")
                expect(root, b"done\n")
            assert child.wait(timeout=10) == root.wait(timeout=10) == 0
            fsync(child_path, os.O_RDONLY)
            for directory in (mnt / "child", mnt):
                fsync(directory, os.O_RDONLY | os.O_DIRECTORY)
            ok("pool", "export", name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
            owner = mount("reopen", False)
            assert child_path.read_bytes() == CHILD
            assert root_path.read_bytes() == ROOT
            ok("pool", "export", name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
            print("exact child and root after reopen")
        finally:
            os.close(release)
            for process in (child, root, owner):
                if process and process.poll() is None:
                    process.kill()
                    process.wait(timeout=10)
            for point in (mnt / "child", mnt):
                if sp.run(["findmnt", "-rn", "-M", point], stdout=sp.DEVNULL, timeout=6).returncode == 0:
                    sp.run(["umount", point], check=True, timeout=10)


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "actor":
        actor(sys.argv[2], sys.argv[3])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("cli", type=Path)
        parser.add_argument("scratch", type=Path)
        parser.add_argument("mode", choices=("plain", "serial", "overlap"))
        args = parser.parse_args()
        scenario(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode)
