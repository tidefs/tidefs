#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count publications through real sequential system calls on the arena mount."""

import argparse
import concurrent.futures
import ctypes
import errno
import mmap
import os
import pathlib
import signal
import subprocess
import tempfile
from contextlib import ExitStack

from run import COPIES, DATA, FRAME, GRAIN, KEY, expect_io, pread, replace_byte, until, word


def syncfs(fd):
    if LIBC.syncfs(fd) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


LIBC = ctypes.CDLL(None, use_errno=True)


def run(bins, work, buffered, cut_shim):
    sockets, locks = work / "sockets", work / "locks"
    sockets.mkdir(mode=0o700)
    locks.mkdir(mode=0o700)
    hosts = []
    try:
        for lane in ("read", "write"):
            proc = subprocess.Popen([bins / "tidefs-arena-host", lane, sockets, locks, "3", "2"])
            hosts.append(proc)
            sock = sockets / f"arena-{lane}.sock"
            until(lambda: sock.is_socket() or proc.poll() is not None, f"{lane} ready")
            assert proc.poll() is None
        cases = [None, "mkdir", "alpha", "beta", "syncfs"]
        if buffered:
            cases += ["export", "fsync", "fdatasync", "fsyncdir", "dsync", "pressure", "mkdir-pressure", "mkdir-only", "damage"]
            if cut_shim:
                cases += ["witness", "one-normal"]
        for count, cut in enumerate(cases, 1):
            case(bins, work, sockets, locks, count, cut, buffered, cut_shim)
    finally:
        for proc in reversed(hosts):
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=6)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=6)


def case(bins, work, sockets, locks, number, cut, buffered, cut_shim):
    scratch = work / f"case-{number}"
    scratch.mkdir()
    member, mount = scratch / "member", scratch / "mnt"
    mount.mkdir()
    name = f"arena-qa-sequential-{number}"
    ids = [f"{number * 4 + i:02x}" * 16 for i in range(1, 4)]
    subprocess.run([bins / "tidefs-arena-seed", member, name, *ids, "8"], input=KEY, check=True, timeout=6)
    owner = None

    def start(env=None):
        nonlocal owner
        mode = ["--buffered-writes"] if buffered else []
        owner = subprocess.Popen([f"tidefsd {name}", member, mount, locks, sockets, name, *ids, *mode],
                                 executable=bins / "tidefs-arena-mount", stdin=subprocess.PIPE, env=env)
        with owner.stdin:
            owner.stdin.write(KEY)
        until(lambda: os.path.ismount(mount) or owner.poll() is not None, f"mount {name}")
        assert owner.poll() is None
        assert pathlib.Path(f"/proc/{owner.pid}/cmdline").read_bytes().split(b"\0")[0] == f"tidefsd {name}".encode()

    def detach(kill, failed=False):
        nonlocal owner
        if kill and owner.poll() is None:
            owner.kill()
            assert owner.wait(timeout=6) == -signal.SIGKILL
        if any(line.split()[4] == str(mount) for line in pathlib.Path("/proc/self/mountinfo").read_text().splitlines()):
            subprocess.run(["umount", *(["-l"] if kill else []), mount], check=True, timeout=6)
        assert owner.wait(timeout=6) == (-signal.SIGKILL if kill else int(failed))
        owner = None

    def selected():
        normal, peer, witness = [pread(member, offset, FRAME) for offset in COPIES]
        assert normal == peer == witness
        return word(normal, 40)

    killed = False
    fenced = False

    def close(fd):
        try:
            os.close(fd)
        except OSError as error:
            if killed and error.errno in (errno.ENOTCONN, errno.EIO, errno.ECONNABORTED):
                return
            if fenced and error.errno == errno.EIO:
                return
            raise

    expected = {"alpha", "beta"}
    latest_attrs = None
    tags = [0x41, 0x42]
    phases = ("mkdir", "alpha", "beta", "syncfs")
    counts = dict.fromkeys(phases, 0)

    def attrs(path):
        st = path.stat()
        return st.st_ino, st.st_mode, st.st_uid, st.st_gid, st.st_nlink, st.st_mtime_ns, st.st_ctime_ns
    ready = scratch / "ready"
    env = None
    if cut in ("witness", "one-normal"):
        env = dict(os.environ, LD_PRELOAD=str(cut_shim), TIDEFS_ARENA_QA_STAGE=cut,
                   TIDEFS_ARENA_QA_ARM=str(scratch / "arm"), TIDEFS_ARENA_QA_READY=str(ready),
                   TIDEFS_ARENA_QA_MEMBER=str(member))
    try:
        start(env)
        first = selected()
        previous = first
        turns = 1 if cut else 64
        prebarrier = cut in ("mkdir", "alpha", "beta", "syncfs")
        with ExitStack() as stack:
            fds = []
            for leaf, flags in ((".", os.O_RDONLY | os.O_DIRECTORY), ("alpha", os.O_RDWR), ("beta", os.O_RDWR)):
                if cut == "dsync" and leaf == "beta":
                    flags |= os.O_DSYNC
                fd = os.open(mount / leaf, flags)
                stack.callback(close, fd)
                fds.append(fd)
            body = stack.enter_context(mmap.mmap(-1, GRAIN))
            for turn in range(turns):
                child = "d" * 252 + f"{turn:03d}"
                for phase in (("mkdir", "syncfs") if cut == "mkdir-only" else phases):
                    if phase == "mkdir":
                        (mount / child).mkdir(mode=0o750)
                        expected.add(child)
                        child_attrs = attrs(mount / child)
                        root_attrs = attrs(mount)
                        assert child_attrs[1] & 0o777 == 0o750 and child_attrs[4] == 2
                        assert root_attrs[4] == len(expected) and root_attrs[5:] == child_attrs[5:]
                        assert set(os.listdir(mount)) == expected
                        assert os.listdir(mount / child) == []
                        latest_attrs = (child, child_attrs, root_attrs)
                    elif phase == "syncfs":
                        if env:
                            before = pread(member, COPIES[0], FRAME)
                            (scratch / "arm").touch()
                            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as threads:
                                request = threads.submit(syncfs, fds[0])
                                try:
                                    until(lambda: ready.exists() or request.done(), f"syncfs {cut}")
                                    assert ready.exists() and not request.done(), request.exception() if request.done() else None
                                    a, b, witness = [pread(member, off, FRAME) for off in COPIES]
                                    assert word(witness, 40) == word(before, 40) + 1
                                    if cut == "witness":
                                        assert a == b == before
                                        tags[:] = (0x41, 0x42)
                                        expected.remove(child)
                                        latest_attrs = None
                                    else:
                                        assert (a, b) in ((witness, before), (before, witness))
                                finally:
                                    detach(kill=True)
                                    killed = True
                                expect_io({errno.ENOTCONN, errno.EIO, errno.ECONNABORTED}, lambda: request.result(timeout=6))
                            break
                        if cut == "export":
                            break
                        if cut == "damage":
                            payload, = [DATA + g * GRAIN for g in range(2, 8)
                                        if pread(member, DATA + g * GRAIN, GRAIN) == bytes([tags[1]]) * GRAIN]
                            replace_byte(member, payload + GRAIN - 1)
                            expect_io({errno.EIO}, lambda: syncfs(fds[0]))
                            expect_io({errno.EIO}, lambda: os.pread(fds[1], 1, 0))
                            expect_io({errno.EIO}, lambda: os.listdir(mount))
                            a, b, witness = [pread(member, off, FRAME) for off in COPIES]
                            assert word(a, 40) == word(b, 40) == first and word(witness, 40) == first + 1
                            tags[:] = (0x41, 0x42)
                            expected.remove(child)
                            latest_attrs = None
                            fenced = True
                            break
                        if cut == "pressure":
                            expect_io({errno.EAGAIN}, lambda: os.pwrite(fds[1], body, 0))
                        if cut == "mkdir-pressure":
                            expect_io({errno.EEXIST}, lambda: os.mkdir(mount / child))
                            assert selected() == first
                            expect_io({errno.EAGAIN}, lambda: os.mkdir(mount / "another"))
                        if cut == "fsync":
                            os.fsync(fds[1])
                        elif cut == "fdatasync":
                            os.fdatasync(fds[1])
                        elif cut == "fsyncdir":
                            os.fsync(fds[0])
                        else:
                            syncfs(fds[0])
                    else:
                        i = phases.index(phase) - 1
                        tag = 0x80 + 2 * turn + i
                        body[:] = bytes([tag]) * GRAIN
                        assert os.pwrite(fds[i + 1], body, 0) == GRAIN
                        tags[i] = tag
                        assert os.pread(fds[i + 1], GRAIN, 0) == body[:]
                    current = selected()
                    delta = current - previous
                    if buffered:
                        want = int(phase == ("beta" if cut == "dsync" else "syncfs"))
                    else:
                        want = int(phase != "syncfs")
                    assert delta == want, (turn, phase, delta, want)
                    counts[phase] += delta
                    previous = current
                    if prebarrier and phase == cut:
                        detach(kill=True)
                        killed = True
                        if buffered and phase != "syncfs":
                            tags[:] = (0x41, 0x42)
                            expected.remove(child)
                            latest_attrs = None
                        break
        if cut == "damage":
            detach(kill=False, failed=True)
        elif not killed:
            selected_count = (1 if buffered else 3) * turns
            before_export = selected()
            assert before_export == first + selected_count - int(cut == "export")
            detach(kill=False)
            assert selected() == first + selected_count
        start()
        assert set(os.listdir(mount)) == expected
        assert mount.stat().st_nlink == len(expected)
        if latest_attrs:
            child, child_attrs, root_attrs = latest_attrs
            assert attrs(mount / child) == child_attrs
            assert attrs(mount) == root_attrs
        for leaf, tag in zip(("alpha", "beta"), tags):
            assert pread(mount / leaf, 0, GRAIN) == bytes([tag]) * GRAIN
        assert pread(member, DATA, 2 * GRAIN) == b"A" * GRAIN + b"B" * GRAIN
        detach(kill=False)
        print(f"PASS: {cut or '64 turns through export'}; {counts}; exact cold names, live bytes and seed grains", flush=True)
    finally:
        if owner is not None:
            detach(kill=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    parser.add_argument("--buffered-writes", action="store_true")
    parser.add_argument("--cut-shim", type=pathlib.Path,
                        help="compiled cut.c for process cuts inside buffered SYNCFS")
    args = parser.parse_args()
    if os.getuid() != 0 or args.disposable_host != os.uname().nodename:
        parser.error("requires root on the named disposable host")
    os.umask(0o027)
    with tempfile.TemporaryDirectory(prefix="cases-", dir=args.bin_dir.parent) as temp:
        run(args.bin_dir.resolve(strict=True), pathlib.Path(temp), args.buffered_writes, args.cut_shim.resolve(strict=True) if args.cut_shim else None)


if __name__ == "__main__":
    main()
