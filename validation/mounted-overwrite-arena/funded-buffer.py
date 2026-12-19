#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise two funded dirty files through the private Linux FUSE carrier."""

import argparse
import errno
import os
import pathlib
import runpy
import select
import socket
import subprocess as sp
import sys
import tempfile

fixture = runpy.run_path(str(pathlib.Path(__file__).with_name("compact-write.py")))
Case, GRAIN, exact, fails, until = [fixture[k] for k in ("Case", "GRAIN", "exact", "fails", "until")]

CLIENT = """
import mmap, os, sys
try:
    mode, path, text = sys.argv[1:]
    f = os.open(path, os.O_RDWR | (os.O_SYNC if mode == 'synchronous' else 0))
    if mode == 'start':
        assert sys.stdin.readline().strip() == 'write'
        mode = 'sync'
    if text:
        data = b''.join(bytes([ord(c)]) * 131072 for c in text)
        with mmap.mmap(-1, len(data)) as aligned:
            aligned[:] = data
            assert os.pwrite(f, aligned, 0) == len(data)
        print('write', flush=True)
    if mode == 'hold':
        mode = sys.stdin.readline().strip()
    if mode == 'sync':
        os.fsync(f)
        print('sync', flush=True)
    os.close(f)
    print('close', flush=True)
except OSError as e:
    print(e.errno, file=sys.stderr, flush=True)
    sys.exit(1)
"""



class BufferedCase(Case):
    def cut_env(self, idx, stage):
        return dict(super().cut_env(idx, stage), TIDEFS_COMPACT_QA_FUNDED_BUFFER="1")

    def client(self, idx, name, text="", mode="hold"):
        proc = sp.Popen([sys.executable, "-c", CLIENT, mode, self.targets[idx] / name, text],
                        stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
        self.procs.append(proc)
        return proc


def line(proc, expected):
    assert select.select([proc.stdout], [], [], 4)[0], ("missing reply", expected)
    assert proc.stdout.readline() == expected


def instruct(client, command):
    client.stdin.write(command + b"\n")
    client.stdin.flush()


def matches(case, idx, alpha, beta):
    for i, c in enumerate(alpha):
        exact(case.read(idx, "alpha", i * GRAIN), c.encode() * GRAIN)
    exact(case.read(idx, "beta"), beta.encode() * GRAIN)


def check_live(readers, alpha, beta):
    for i, c in enumerate(alpha):
        assert os.pread(readers[0], GRAIN, i * GRAIN) == c.encode() * GRAIN
    assert os.pread(readers[1], GRAIN, 0) == beta.encode() * GRAIN


def refused(fd):
    try:
        os.pwrite(fd, b'L' * GRAIN, 0)
    except OSError as error:
        assert error.errno == errno.EAGAIN, error
    else:
        raise AssertionError("accepted a different/unfunded WRITE")


def exercise(case, outcome):
    case.lane("read")
    # A two-job, three-grain lead and one-job, two-grain peer share the
    # same WRITE workers. Only the lead gets the buffered mount option.
    case.lane("write", held_pool=0, prepaid=True)
    owner = case.mount(0, cut="before-witness", generation=4, separate=True, prepaid=True)
    peer = case.mount(1, separate=True, prepaid=True)
    old = case.choices(0)
    if outcome == "baseline":
        (case.path / "arm").touch()
        alpha = case.client(0, "alpha", "Xx")
        until(lambda: alpha.poll() is not None or (case.path / "cut-ready").exists(), "missing control write cut")
        assert alpha.poll() is None, (alpha.stdout.read(), alpha.stderr.read())
        assert not select.select([alpha.stdout], [], [], 0.1)[0], "control WRITE already replied"
        (case.path / "cut-release").touch()
        line(alpha, b"write\n")
        instruct(alpha, b"sync")
        exact(alpha, b"sync\nclose\n")
        case.stop(0, owner)
        mounted = case.mount(0, writable=False)
        matches(case, 0, "Xx", "C")
        case.stop(0, mounted)
        case.stop(1, peer)
        print("PASS control waits for the barrier before ordinary WRITE replies", flush=True)
        return

    alpha = case.client(0, "alpha", "Xx")
    beta = case.client(0, "beta", "Y")
    line(alpha, b"write\n")
    line(beta, b"write\n")
    newer = case.client(0, "beta", "Z")
    line(newer, b"write\n")
    # Spawn before this process holds FUSE descriptors. Linux close_range
    # in a vfork child would send FLUSH on inherited fds and can block.
    peer_write = case.client(1, "alpha", "Pp", mode="start") if outcome != "parked-kill" else None
    fds = [os.open(case.targets[0] / name, os.O_RDONLY) for name in ("alpha", "beta")]
    fds.extend(os.open(case.targets[0] / "alpha", flags) for flags in (os.O_RDWR, os.O_RDWR | os.O_SYNC))
    check_live(fds, "Xx", "Z")
    assert case.choices(0) == old
    case.grain(0, 3, 0)
    case.grain(0, 4, 0)
    for fd in fds[2:]:
        refused(fd)
    check_live(fds, "Xx", "Z")
    assert case.choices(0) == old
    if outcome == "parked-kill":
        case.kill(0, owner)
        assert case.choices(0) == old
        expected = ("AB", "C")
    else:
        (case.path / "arm").touch()
        instruct(alpha, b"sync")
        until(lambda: (case.path / "cut-ready").exists(), "missing covering barrier")
        assert alpha.poll() is None and case.choices(0) == old
        # Linux can hold same-inode reads above FUSE while fsync is pending.
        # A separate inode must still supply the exact accepted live bytes.
        assert os.pread(fds[1], GRAIN, 0) == b"Z" * GRAIN
        # A clean peer and its exact bytes make progress on the same host service.
        instruct(peer_write, b"write")
        exact(peer_write, b"write\nsync\nclose\n")
        if outcome == "active-kill":
            case.kill(0, owner)
            assert alpha.wait(timeout=4) != 0 and alpha.stdout.read() == b""
            assert case.choices(0) == old
            expected = ("AB", "C")
        elif outcome == "eio":
            (case.path / "cut-fail").touch()
            (case.path / "cut-release").touch()
            fails(alpha, errno.EIO)
            instruct(beta, b"sync")
            fails(beta, errno.EIO)
            instruct(newer, b"close")
            fails(newer, errno.EIO)
            for fd in fds:
                try:
                    os.close(fd)
                except OSError as error:
                    assert error.errno == errno.EIO, error
            fds.clear()
            case.stop(0, owner, clean=False)
            assert case.choices(0)[:2] == old[:2]
            expected = ("AB", "C")
        else:
            (case.path / "cut-release").touch()
            exact(alpha, b"sync\nclose\n")
            left = case.choices(0)
            assert left[0] == left[1] == left[2] and left[0] != old[0]
            if outcome == "left-only":
                case.kill(0, owner)
                assert case.choices(0) == left
                expected = ("Xx", "C")
            else:
                # Cover the peer edit via close, from a different valid handle.
                instruct(beta, b"close")
                exact(beta, b"close\n")
                instruct(newer, b"sync")
                exact(newer, b"sync\nclose\n")
                selected = case.choices(0)
                assert selected[0] == selected[1] == selected[2] and selected[0] != left[0]
                for fd in fds:
                    os.close(fd)
                fds.clear()
                case.stop(0, owner)
                expected = ("Xx", "Z")
    for fd in fds:
        try:
            os.close(fd)
        except OSError as error:
            assert error.errno in (errno.ENOTCONN, errno.EIO), error
    selected = case.choices(0)
    mounted = case.mount(0, writable=False)
    matches(case, 0, *expected)
    case.stop(0, mounted)
    assert case.choices(0) == selected
    if peer_write is not None:
        case.check_alpha(1, ord("P"))
    case.stop(1, peer)
    print(f"PASS {outcome}: exact live bytes, charge refusal and cold {expected}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-host", required=True)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("outcome", nargs="+", choices=("baseline", "parked-kill", "active-kill", "eio", "left-only", "both"))
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    with tempfile.TemporaryDirectory(prefix="compact-funded-") as temp:
        root = pathlib.Path(temp)
        shim, wire = root / "cut.so", root / "wire.so"
        for name, output in (("cut.c", shim), ("write-flags.c", wire)):
            sp.run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o", output,
                    pathlib.Path(__file__).with_name(name), "-ldl"], check=True, timeout=15)
        for outcome in args.outcome:
            scratch = root / outcome
            scratch.mkdir()
            case = BufferedCase(scratch, args.bin_dir.resolve(), shim, wire, pair=True, overlap=True)
            try:
                exercise(case, outcome)
            except BaseException:
                print((scratch / "children.log").read_text(errors="replace"), flush=True)
                raise
            finally:
                case.close()


if __name__ == "__main__":
    main()
