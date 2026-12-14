#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise compact WRITE, publication, and process-cut recovery on Linux."""

import argparse
import errno
import os
import pathlib
import runpy
import socket
import struct
import subprocess as sp
import sys
import tempfile

helpers = runpy.run_path(str(pathlib.Path(__file__).with_name("compact-read.py")))
KEY, GRAIN, DATA = [helpers[key] for key in ("KEY", "GRAIN", "DATA")]
attached, mounted, exact, fails, until = [helpers[key] for key in ("attached", "mounted", "exact", "fails", "until")]
SELECTOR = (282624, 286720, 290816)
WRITE = """
import mmap, os, sys
try:
    with open(sys.argv[1], 'r+b', buffering=0) as f, mmap.mmap(-1, int(sys.argv[3])) as buf:
        buf[:] = bytes([int(sys.argv[2])]) * len(buf)
        assert os.pwrite(f.fileno(), buf, int(sys.argv[4])) == len(buf)
        os.fsync(f.fileno())
except OSError as e:
    print(e.errno, file=sys.stderr)
    sys.exit(1)
"""


class Case:
    def __init__(self, path, bins, shim):
        self.path, self.bins, self.shim = path, bins, shim
        self.sockets, self.locks = [path / name for name in ("sockets", "locks")]
        for directory in (self.sockets, self.locks):
            directory.mkdir(mode=0o700)
        self.targets = [path / "a", path / "b"]
        self.members = [path / "ma", path / "mb"]
        self.ids = [tuple(f"{byte:02x}" * 16 for byte in values) for values in ((1, 2, 3), (4, 5, 6))]
        self.procs, self.log = [], (path / "children.log").open("w+b")
        for target in self.targets:
            target.mkdir()
        for member, ids in zip(self.members, self.ids):
            assert self.launch("tidefs-compact-qa-media", "seed", member, *ids, "base", key=True).wait(timeout=4) == 0

    def launch(self, program, *args, key=False, env=None):
        binary = self.bins / program
        proc = sp.Popen([binary, *map(str, args)], stdin=sp.PIPE if key else sp.DEVNULL,
                        stdout=self.log, stderr=self.log, env=env)
        self.procs.append(proc)
        if key:
            proc.stdin.write(KEY)
            proc.stdin.close()
            proc.stdin = None
        return proc

    def lane(self, lane, hold=False):
        # The first writable epoch leaves grain 3 as the first free row.
        gate = (*self.ids[0][:2], 3, self.path) if hold else ()
        worker = self.launch("tidefs-compact-qa-media", lane, self.sockets, self.locks, 2, *gate)
        until(lambda: (self.sockets / f"arena-{lane}.sock").exists(), f"{lane} lane startup")
        return worker

    def mount(self, idx, writable=True, cut=None):
        target = self.targets[idx]
        env = None
        if cut:
            env = dict(os.environ, LD_PRELOAD=str(self.shim), TIDEFS_ARENA_QA_STAGE=cut,
                       TIDEFS_ARENA_QA_ARM=str(self.path / "arm"),
                       TIDEFS_ARENA_QA_MEMBER=str(self.members[idx]),
                       TIDEFS_ARENA_QA_READY=str(self.path / "cut-ready"),
                       TIDEFS_ARENA_QA_RELEASE=str(self.path / "cut-release"),
                       TIDEFS_ARENA_QA_FAIL=str(self.path / "cut-fail"))
        flags = ("--write",) if writable else ()
        proc = self.launch("tidefs-compact-qa-mount", self.members[idx], target,
                           self.locks, self.sockets, f"compact-qa-{idx}", *self.ids[idx],
                           *flags, key=True, env=env)
        until(lambda: proc.poll() is not None or mounted(target), "compact mount startup")
        assert proc.poll() is None
        return proc

    def child(self, script, *args):
        proc = sp.Popen([sys.executable, "-c", script, *map(str, args)], stdout=sp.PIPE, stderr=sp.PIPE)
        self.procs.append(proc)
        return proc

    def write(self, idx, name, byte, size=GRAIN, offset=0):
        return self.child(WRITE, self.targets[idx] / name, byte, size, offset)

    def read(self, idx, name, offset=0, size=GRAIN):
        return self.child(helpers["READ"], self.targets[idx] / name, offset, size)

    def stop(self, idx, proc, clean=True):
        sp.run(["umount", "--no-canonicalize", self.targets[idx]], check=True, timeout=4)
        assert (proc.wait(timeout=4) == 0) == clean

    def kill(self, idx, proc):
        proc.kill()
        assert proc.wait(timeout=4) != 0
        sp.run(["umount", "--lazy", "--no-canonicalize", self.targets[idx]], check=True, timeout=4)

    def choices(self, idx):
        with self.members[idx].open("rb", buffering=0) as f:
            return [os.pread(f.fileno(), 4096, offset) for offset in SELECTOR]

    def head(self, idx):
        choices = self.choices(idx)
        assert choices[0] == choices[1] == choices[2]
        assert choices[0][:8] == b"TIDERNG1"
        return struct.unpack_from("<QQQQ", choices[0], 40)

    def grain(self, idx, number, value):
        with self.members[idx].open("rb", buffering=0) as f:
            assert os.pread(f.fileno(), GRAIN, DATA + number * GRAIN) == bytes([value]) * GRAIN

    def close(self):
        for proc in reversed(self.procs):
            if proc.poll() is None:
                proc.kill()
        for proc in reversed(self.procs):
            proc.wait(timeout=3)
        for target in self.targets:
            if attached(target):
                sp.run(["umount", "--lazy", "--no-canonicalize", target], check=True, timeout=4)
        self.log.close()


def progress(case):
    case.lane("read")
    case.lane("write", hold=True)
    a, b = [case.mount(idx) for idx in (0, 1)]
    assert case.head(0) == (3, 11, 2, 0)
    fails(case.write(0, "alpha", ord("X"), 4096), errno.EOPNOTSUPP)
    held = case.write(0, "alpha", ord("X"))
    until(lambda: (case.path / "started").exists(), "WRITE did not reach shared worker")
    assert held.poll() is None
    assert case.head(0) == (3, 11, 2, 0)
    case.grain(0, 3, 0)
    exact(case.read(0, "beta"), b"C" * GRAIN)
    exact(case.write(1, "beta", ord("Z")), b"")
    exact(case.read(1, "beta"), b"Z" * GRAIN)
    assert held.poll() is None
    (case.path / "release").touch(exist_ok=False)
    exact(held, b"")
    assert case.head(0) == (4, 15, 2, 2)
    exact(case.read(0, "alpha"), b"X" * GRAIN)
    for i in range(2, 25):
        value = 64 + i
        exact(case.write(0, "alpha", value), b"")
        g, slot, epoch, seq = case.head(0)
        n = i % 8
        bank = 11 if (i // 8) % 2 == 0 else 0
        assert (g, slot, epoch, seq) == (3 + i, bank + (n + 3 if n else 0), 2, 2 * i)
    for i, orig in enumerate(b"ABC"):
        case.grain(0, i, orig)
    for i in range(6, 64):
        case.grain(0, i, 0)
    case.stop(0, a)
    case.stop(1, b)
    a, b = [case.mount(i, writable=False) for i in (0, 1)]
    exact(case.read(0, "alpha"), bytes([88]) * GRAIN)
    exact(case.read(0, "alpha", GRAIN), b"B" * GRAIN)
    exact(case.read(1, "beta"), b"Z" * GRAIN)
    case.stop(0, a)
    case.stop(1, b)
    print("PASS held shared WRITE allows disjoint READ and cross-Pool WRITE; 24 exact writes cross three folds", flush=True)


def cut(case, stage, damage=False):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0, cut=stage)
    old = case.head(0)
    (case.path / "arm").touch()
    writer = case.write(0, "alpha", ord("X"))
    until(lambda: (case.path / "cut-ready").exists(), f"missing {stage} publisher cut")
    assert writer.poll() is None
    exact(case.read(0, "beta"), b"C" * GRAIN)
    case.grain(0, 3, ord("X"))
    frames = case.choices(0)
    assert (frames[0] != frames[1]) == (stage == "one-normal")
    if stage == "before-witness":
        assert frames[0] == frames[2] and case.head(0) == old
        if damage:
            # The worker already returned Done. Damage the exact prepared
            # grain while the publisher is held before the witness barrier.
            helpers["mutate"](case.members[0], DATA + 3 * GRAIN)
        else:
            (case.path / "cut-fail").touch()
        (case.path / "cut-release").touch()
        fails(writer, errno.EIO)
        fails(case.read(0, "beta"), errno.EIO)
        after = case.choices(0)
        assert after[:2] == frames[:2]
        if damage:
            assert after[2] != frames[2], "normal copies must stay old after a prepared witness"
        else:
            assert after == frames
        case.stop(0, owner, clean=False)
    else:
        case.kill(0, owner)
        writer.communicate(timeout=4)
        assert writer.returncode != 0
    owner = case.mount(0, writable=False)
    exact(case.read(0, "alpha"), (b"X" if stage == "one-normal" else b"A") * GRAIN)
    exact(case.read(0, "alpha", GRAIN), b"B" * GRAIN)
    case.grain(0, 0, ord("A"))
    case.stop(0, owner)
    if damage:
        print("PASS post-receipt body damage refuses selection before moving either normal", flush=True)
    else:
        print(f"PASS {stage} publication cut: exact {'successor' if stage == 'one-normal' else 'predecessor'} on open", flush=True)


def lost_terminal(case):
    case.lane("read")
    worker = case.lane("write", hold=True)
    owner = case.mount(0)
    old = case.head(0)
    writer = case.write(0, "alpha", ord("X"))
    until(lambda: (case.path / "started").exists(), "WRITE not admitted before service death")
    worker.kill()
    assert worker.wait(timeout=4) != 0
    fails(writer, errno.EIO)
    assert owner.poll() is None
    fails(case.read(0, "beta"), errno.EIO)
    fails(case.write(0, "beta", ord("Y")), errno.EIO)
    assert case.head(0) == old
    case.grain(0, 3, 0)
    case.stop(0, owner, clean=False)
    owner = case.mount(0, writable=False)
    exact(case.read(0, "alpha"), b"A" * GRAIN)
    case.stop(0, owner)
    print("PASS admitted WRITE socket EOF fences live owner; reopen keeps old selection", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    with tempfile.TemporaryDirectory(prefix="compact-write-") as temp:
        directory = pathlib.Path(temp)
        shim = directory / "cut.so"
        sp.run(["cc", "-shared", "-fPIC", "-o", shim, pathlib.Path(__file__).with_name("cut.c"), "-ldl"], check=True, timeout=15)
        for entry in ("progress", "before-witness", "witness", "one-normal", "staged-damage", "lost-terminal"):
            scratch = directory / entry
            scratch.mkdir()
            case = Case(scratch, args.bin_dir.resolve(), shim)
            try:
                if entry == "progress":
                    progress(case)
                elif entry == "lost-terminal":
                    lost_terminal(case)
                elif entry == "staged-damage":
                    cut(case, "before-witness", damage=True)
                else:
                    cut(case, entry)
            except BaseException:
                case.log.seek(0)
                sys.stderr.buffer.write(case.log.read())
                raise
            finally:
                case.close()


if __name__ == "__main__":
    main()
