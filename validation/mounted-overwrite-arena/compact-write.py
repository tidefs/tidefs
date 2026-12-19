#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise compact WRITE, publication, and process-cut recovery on Linux."""

import argparse
import errno
from functools import partial
import os
import pathlib
import runpy
import signal
import socket
import struct
import subprocess as sp
import sys
import tempfile
import time

helpers = runpy.run_path(str(pathlib.Path(__file__).with_name("compact-read.py")))
KEY, GRAIN, DATA = [helpers[key] for key in ("KEY", "GRAIN", "DATA")]
attached, mounted, exact, fails, until = [helpers[key] for key in ("attached", "mounted", "exact", "fails", "until")]
SELECTOR = (282624, 286720, 290816)
WRITE = """
import mmap, os, sys
try:
    with open(sys.argv[1], 'r+b', buffering=0) as f, mmap.mmap(-1, int(sys.argv[3])) as buf:
        split = len(buf) // 2 if sys.argv[5] != "None" else len(buf)
        buf[:split] = bytes([int(sys.argv[2])]) * split
        if split < len(buf):
            buf[split:] = bytes([int(sys.argv[5])]) * (len(buf) - split)
        assert os.pwrite(f.fileno(), buf, int(sys.argv[4])) == len(buf)
        os.fsync(f.fileno())
except OSError as e:
    print(e.errno, file=sys.stderr)
    sys.exit(1)
"""


class Case:
    def __init__(self, path, bins, shim, wire, pair, overlap=False, write_trace=False, writeback=False,
                 group=False, third_pool=False):
        self.path, self.bins, self.shim, self.wire, self.pair = path, bins, shim, wire, pair
        self.overlap = overlap
        self.write_trace = write_trace
        self.writeback = writeback
        self.group = group
        self.sockets, self.locks = [path / name for name in ("sockets", "locks")]
        for directory in (self.sockets, self.locks):
            directory.mkdir(mode=0o700)
        names = "abc" if third_pool else "ab"
        self.targets = [path / name for name in names]
        self.members = [path / f"m{name}" for name in names]
        self.ids = [tuple(f"{3 * i + j:02x}" * 16 for j in (1, 2, 3)) for i in range(len(names))]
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

    def lane(self, lane, hold=False, stage=None, hint_error=False, hold_tail=None, held_pool=0,
             protected=False, hold_unread=None, trace_file="write.rows", prepaid=False):
        # The first writable epoch leaves grain 3 as the first free row.
        gates = (*self.ids[held_pool][:2], 3, self.path) if hold else ()
        if hold_tail is not None:
            gates += (*self.ids[held_pool][:2], 5, hold_tail)
        cap = 1 if self.pair and not (self.overlap or self.group) and lane == "write" else 2
        env = self.cut_env(0, stage) if stage else None
        if lane == "write" and (self.write_trace or self.group):
            env = dict(os.environ if env is None else env, TIDEFS_COMPACT_QA_WRITE_TRACE=str(self.path / trace_file),
                       TIDEFS_COMPACT_QA_ADMISSION_TRACE="1")
            env.pop("TIDEFS_COMPACT_QA_HOLD_UNREAD", None)
            if hold_unread is not None:
                env["TIDEFS_COMPACT_QA_HOLD_UNREAD"] = str(hold_unread)
        else:
            assert hold_unread is None
        if lane == "write" and self.writeback:
            env = dict(self.cut_env(0, stage or "writeback") if env is None else env,
                       TIDEFS_COMPACT_QA_WRITEBACK="1", TIDEFS_ARENA_QA_WRITEBACK_LOG=str(self.path / "hints"))
            if hint_error:
                env["TIDEFS_ARENA_QA_WRITEBACK_FAIL"] = "1"
        if protected or prepaid:
            assert lane == "write" and cap == 2
            command = ("write-prepaid" if prepaid else "write-protected", self.sockets, self.locks, 5,
                       self.ids[held_pool][0], self.ids[1 - held_pool][0])
        else:
            command = (lane, self.sockets, self.locks, cap)
        worker = self.launch("tidefs-compact-qa-media", *command, *gates, env=env)
        until(lambda: (self.sockets / f"arena-{lane}.sock").exists(), f"{lane} lane startup")
        return worker

    def cut_env(self, idx, stage):
        return dict(os.environ, LD_PRELOAD=str(self.shim), TIDEFS_ARENA_QA_STAGE=stage,
                    TIDEFS_ARENA_QA_ARM=str(self.path / "arm"),
                    TIDEFS_ARENA_QA_MEMBER=str(self.members[idx]),
                    TIDEFS_ARENA_QA_READY=str(self.path / "cut-ready"),
                    TIDEFS_ARENA_QA_RELEASE=str(self.path / "cut-release"),
                    TIDEFS_ARENA_QA_FAIL=str(self.path / "cut-fail"))

    def mount(self, idx, writable=True, cut=None, generation=None, valid=True, separate=False,
              refusal=None, prepaid=False):
        assert refusal is None or not valid
        target = self.targets[idx]
        env = self.cut_env(idx, cut) if cut else None
        if not valid:
            env = dict(os.environ) if env is None else env
            env.pop("LD_PRELOAD", None)
        if generation is not None:
            env["TIDEFS_ARENA_QA_GENERATION"] = str(generation)
        # A failed-import probe reaches recovery with no wire interposer.
        # The interposer opens its log with O_EXCL; the previous writable
        # mount's log must not be able to manufacture the expected failure.
        if writable and self.pair and valid:
            env = dict(os.environ) if env is None else env
            preload = env.get("LD_PRELOAD")
            env["LD_PRELOAD"] = f"{preload}:{self.wire}" if preload else str(self.wire)
            env["TIDEFS_ARENA_QA_WRITE_FLAGS"] = str(self.path / f"wire-{idx}")
        if self.group or separate:
            env = dict(os.environ) if env is None else env
            # Compare the same two-flight path with only grouping toggled.
            env.pop("TIDEFS_COMPACT_QA_CHECKPOINT_GROUP", None)
            env.pop("TIDEFS_COMPACT_OWNER_TRACE", None)
            if writable and not separate:
                env["TIDEFS_COMPACT_QA_CHECKPOINT_GROUP"] = "1"
        if prepaid:
            assert writable and separate
            flags = ("--write-prepaid",)
        else:
            flags = (("--write-overlap" if self.overlap or self.group else "--write"),) if writable else ()
        start = os.fstat(self.log.fileno()).st_size if refusal else None
        proc = self.launch("tidefs-compact-qa-mount", self.members[idx], target,
                           self.locks, self.sockets, f"compact-qa-{idx}", *self.ids[idx],
                           *flags, key=True, env=env)
        if not valid:
            assert proc.wait(timeout=4) != 0 and not attached(target)
            if start is not None:
                observed = os.pread(self.log.fileno(), 4096, start)
                assert refusal in observed, observed
            return proc
        until(lambda: proc.poll() is not None or mounted(target), "compact mount startup")
        assert proc.poll() is None
        return proc

    def child(self, script, *args):
        proc = sp.Popen([sys.executable, "-c", script, *map(str, args)], stdout=sp.PIPE, stderr=sp.PIPE)
        self.procs.append(proc)
        return proc

    def write(self, idx, name, byte, size=GRAIN, offset=0, right=None):
        return self.child(WRITE, self.targets[idx] / name, byte, size, offset, right)

    def alpha(self, idx, byte):
        return self.write(idx, "alpha", byte, 2 * GRAIN if self.pair else GRAIN,
                          right=byte + 32 if self.pair else None)

    def check_alpha(self, idx, byte, selected=True):
        exact(self.read(idx, "alpha"), bytes([byte]) * GRAIN)
        right = byte + 32 if self.pair and selected else ord("B")
        exact(self.read(idx, "alpha", GRAIN), bytes([right]) * GRAIN)

    def check_wire(self, idx, expected):
        rows = [line.split() for line in (self.path / f"wire-{idx}").read_text().splitlines()]
        init, = [tuple(map(int, row[1:])) for row in rows if row[0] == "INIT"]
        minor, cap, size, pages = init
        assert minor >= 28 and cap and size == GRAIN * 2 and pages == size // os.sysconf("SC_PAGESIZE"), init
        writes = [tuple(map(int, row[4:])) for row in rows if row[0] == "W"]
        assert writes == [(0, length) for length in expected], writes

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

    def physical(self, idx, number):
        with self.members[idx].open("rb", buffering=0) as f:
            return os.pread(f.fileno(), GRAIN, DATA + number * GRAIN)

    def grain(self, idx, number, value):
        assert self.physical(idx, number) == bytes([value]) * GRAIN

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
    held = case.alpha(0, ord("X"))
    until(lambda: (case.path / "started").exists(), "WRITE did not reach shared worker")
    assert held.poll() is None
    assert case.head(0) == (3, 11, 2, 0)
    case.grain(0, 3, 0)
    if case.pair:
        case.grain(0, 4, 0)
        case.check_wire(0, [4096, 2 * GRAIN])
    exact(case.read(0, "beta"), b"C" * GRAIN)
    held_start = time.monotonic_ns()
    if case.pair:
        # Two workers and three charged grains: a second pair does not fit.
        old = case.head(1)
        fails(case.alpha(1, ord("Z")), errno.EAGAIN)
        assert case.head(1) == old
        case.grain(1, 3, 0)
        case.grain(1, 4, 0)
        case.check_wire(1, [2 * GRAIN])
    exact(case.write(1, "beta", ord("Z")), b"")
    exact(case.read(1, "beta"), b"Z" * GRAIN)
    assert held.poll() is None
    release = time.monotonic_ns()
    (case.path / "release").touch(exist_ok=False)
    exact(held, b"")
    if case.write_trace:
        decoder = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))
        until(lambda: (case.path / "write.rows").stat().st_size == 3 * decoder["BROKER"].size,
              "missing broker gate records")
        busy, other, held_row = decoder["broker_rows"](case.path / "write.rows")
        assert [row[13] for row in (busy, other, held_row)] == [2, 1, 1]
        for row, idx, owner in ((busy, 1, b), (other, 1, b), (held_row, 0, a)):
            assert row[:3] == (*map(bytes.fromhex, case.ids[idx][:2]), owner.pid)
        assert busy[7] == 2 and busy[9:12] == (0, 0, 0)
        assert other[7] == 1 and held_row[7] == 2
        for row in (busy, other, held_row):
            bounds = [row[8], *row[14:], row[9] or row[12]]
            assert bounds == sorted(bounds) and all(t > 0 for t in bounds)
        assert held_row[10] <= held_start <= busy[8] <= other[10] <= other[11] <= release <= held_row[11]
        print("PASS WRITE trace distinguishes a held worker, cross-Pool progress, and a Busy without execution", flush=True)
    turn = 3 if case.pair else 2
    assert case.head(0) == (4, 15, 2, turn)
    case.check_alpha(0, ord("X"))
    for i in range(2, 25):
        value = 64 + i
        exact(case.alpha(0, value), b"")
        g, slot, epoch, seq = case.head(0)
        n = i % 8
        bank = 11 if (i // 8) % 2 == 0 else 0
        assert (g, slot, epoch, seq) == (3 + i, bank + (n + 3 if n else 0), 2, turn * i)
    for i, orig in enumerate(b"ABC"):
        case.grain(0, i, orig)
    for i in range(9 if case.pair else 6, 64):
        case.grain(0, i, 0)
    case.stop(0, a)
    case.stop(1, b)
    a, b = [case.mount(i, writable=False) for i in (0, 1)]
    case.check_alpha(0, 88)
    exact(case.read(1, "beta"), b"Z" * GRAIN)
    case.stop(0, a)
    case.stop(1, b)
    if case.pair:
        print("PASS 24 pair writes cross three folds; held pair leaves credit for a narrow WRITE but not another pair", flush=True)
    else:
        print("PASS held shared WRITE allows disjoint READ and cross-Pool WRITE; 24 exact writes cross three folds", flush=True)


def last_worker(case):
    case.lane("read")
    case.lane("write", hold=True)
    a, b = [case.mount(idx) for idx in (0, 1)]
    held = case.write(0, "beta", ord("Y"))
    until(lambda: (case.path / "started").exists(), "narrow WRITE did not reach worker")
    assert held.poll() is None
    case.grain(0, 3, 0)
    exact(case.alpha(1, ord("Z")), b"")
    case.check_wire(1, [2 * GRAIN])
    assert case.head(1) == (4, 15, 2, 3)
    case.check_alpha(1, ord("Z"))
    assert held.poll() is None
    (case.path / "release").touch(exist_ok=False)
    exact(held, b"")
    case.stop(0, a)
    case.stop(1, b)
    print("PASS one 256 KiB FUSE WRITE selects both grains with only one free WRITE worker", flush=True)


def check_width_receipt(row, ids, pid, birth, grain, width, status, *, epoch=2):
    who = (*map(bytes.fromhex, ids[:2]), pid)
    assert row[:8] == (*who, birth, epoch, birth, grain, width), row
    assert row[13] == status, row
    if status == 2:
        assert row[9:12] == (0, 0, 0), row
    else:
        assert 0 < row[9] <= row[10] <= row[11], row


def check_peer_width_receipts(rows, ids, pid):
    refused, done = rows
    check_width_receipt(refused, ids, pid, 1, 3, 2, 2)
    check_width_receipt(done, ids, pid, 4, 3, 1, 1)


def peer_width(case, held, protected):
    peer = 1 - held
    tail_gate = case.path / "held-tail"
    tail_gate.mkdir()
    case.lane("read")
    if protected:
        # Must fail before binding; a mistaken broker must not own the socket.
        for grains, leader, guest in ((4, 0, 1), (6, 0, 1), (5, 0, 0)):
            start = os.fstat(case.log.fileno()).st_size
            proc = case.launch("tidefs-compact-qa-media", "write-protected", case.sockets,
                               case.locks, grains, case.ids[leader][0], case.ids[guest][0])
            assert proc.wait(timeout=3) != 0
            observed = os.pread(case.log.fileno(), 4096, start)
            error = b"protected compact WRITE requires distinct nonzero Pools and five host payload grains"
            assert error in observed, observed
            assert not (case.sockets / "arena-write.sock").exists()
    case.lane("write", hold=True, hold_tail=tail_gate, held_pool=held, protected=protected)
    owners = [case.mount(idx, separate=True) for idx in range(len(case.targets))]
    heads = [case.head(idx) for idx in range(len(owners))]
    assert heads == [(3, 11, 2, 0)] * len(owners)
    if protected:
        # Even with all three workers idle, an authenticated third Pool
        # cannot borrow the two configured reservations.
        fails(case.alpha(2, ord("U")), errno.EAGAIN)
        assert case.head(2) == heads[2]
        for grain in (3, 4):
            case.grain(2, grain, 0)
        exact(case.read(2, "beta"), b"C" * GRAIN)
    alpha = case.alpha(held, ord("X"))
    until((case.path / "started").exists, "wide write did not enter first WRITE worker")
    beta = case.write(held, "beta", ord("Y"))
    until((tail_gate / "started").exists, "narrow write did not enter second WRITE worker")

    if protected:
        exact(case.alpha(peer, ord("Z")), b"")
        assert case.head(peer) == (4, 15, 2, 3)
        case.check_alpha(peer, ord("Z"))
        exact(case.read(peer, "beta"), b"C" * GRAIN)
        case.check_wire(peer, [2 * GRAIN])
    else:
        fails(case.alpha(peer, ord("Z")), errno.EAGAIN)
        assert case.head(peer) == heads[peer]
        for grain in (3, 4):
            case.grain(peer, grain, 0)
        exact(case.write(peer, "beta", ord("Q")), b"")
        # Busy consumes reservation numbers without issuing body I/O.
        assert case.head(peer) == (4, 15, 2, 5)
        exact(case.read(peer, "beta"), b"Q" * GRAIN)
        case.check_alpha(peer, ord("A"), selected=False)
        case.check_wire(peer, [2 * GRAIN, GRAIN])
    broker = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))
    trace = case.path / "write.rows"
    until(lambda: trace.exists() and trace.stat().st_size >= 2 * broker["BROKER"].size,
          "missing exact refusal and completion receipts")
    rows = broker["broker_rows"](trace)
    if protected:
        refused, done = rows
        check_width_receipt(refused, case.ids[2], owners[2].pid, 1, 3, 2, 2)
        check_width_receipt(done, case.ids[peer], owners[peer].pid, 1, 3, 2, 1)
    else:
        check_peer_width_receipts(rows, case.ids[peer], owners[peer].pid)
    assert alpha.poll() is None and beta.poll() is None
    assert case.head(held) == heads[held]
    for grain in (3, 4, 5):
        case.grain(held, grain, 0)

    (case.path / "release").touch(exist_ok=False)
    exact(alpha, b"")
    assert case.head(held) == (4, 15, 2, 3)
    assert beta.poll() is None
    (tail_gate / "release").touch(exist_ok=False)
    exact(beta, b"")
    assert case.head(held) == (5, 16, 2, 5)
    case.check_wire(held, [2 * GRAIN, GRAIN])
    for idx, owner in enumerate(owners):
        case.stop(idx, owner)
    for idx in range(len(owners)):
        owner = case.mount(idx, writable=False)
        alpha = "X" if idx == held else "Z" if idx == peer and protected else "A"
        beta = "Y" if idx == held else "Q" if idx == peer and not protected else "C"
        case.check_alpha(idx, ord(alpha), selected=alpha != "A")
        exact(case.read(idx, "beta"), beta.encode() * GRAIN)
        for grain, original in enumerate(b"ABC"):
            case.grain(idx, grain, original)
        case.stop(idx, owner)
    print(f"PASS held Pool {held}: peer {'wide' if protected else 'narrow'} WRITE completes", flush=True)


def protected_owner_death(case, held, prepaid=False):
    peer = 1 - held
    tail_gate = case.path / "held-tail"
    tail_gate.mkdir()
    case.lane("read")
    broker = case.lane("write", hold=True, hold_tail=tail_gate, held_pool=held, protected=True, prepaid=prepaid)
    old_owner, live_owner = (case.mount(idx, separate=True, prepaid=prepaid) for idx in (held, peer))
    old = case.choices(held)
    assert case.head(held) == case.head(peer) == (3, 11, 2, 0)
    record = case.locks / case.ids[held][0]

    def record_identity():
        st = record.stat()
        return st.st_dev, st.st_ino, record.read_bytes()

    original = record_identity()
    alpha = case.alpha(held, ord("X"))
    until((case.path / "started").exists, "wide provider did not enter its gate")
    beta = case.write(held, "beta", ord("Y"))
    until((tail_gate / "started").exists, "narrow provider did not enter its gate")
    case.check_wire(held, [2 * GRAIN, GRAIN])
    assert alpha.poll() is None and beta.poll() is None
    case.kill(held, old_owner)
    for writer in (alpha, beta):
        out, _ = writer.communicate(timeout=3)
        assert writer.returncode != 0 and out == b""

    def refuse_takeover():
        case.mount(held, valid=False, separate=True, refusal=b"still has delegated member I/O in flight")
        assert record_identity() == original
        assert case.choices(held) == old

    trace = case.path / "write.rows"
    wire = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))

    def receipt(index, idx, owner, birth, grain, width, status, *, epoch=2):
        until(lambda: trace.exists() and trace.stat().st_size >= (index + 1) * wire["BROKER"].size,
              f"missing WRITE broker row {index}")
        rows = wire["broker_rows"](trace)
        assert len(rows) == index + 1, rows
        check_width_receipt(rows[index], case.ids[idx], owner.pid, birth, grain, width, status, epoch=epoch)

    refuse_takeover()
    for grain in (3, 4, 5):
        case.grain(held, grain, 0)
    exact(case.alpha(peer, ord("Z")), b"")
    assert case.head(peer) == (4, 15, 2, 3)
    receipt(0, peer, live_owner, 1, 3, 2, 1)
    case.check_alpha(peer, ord("Z"))
    assert case.choices(held) == old
    case.grain(held, 5, 0)

    # Release just one old provider. Closing its socket suppresses the
    # terminal send, but the broker must drain the work and keep the other
    # provider's lock. The exact writes prove this was not a timed-out gate.
    (case.path / "release").touch(exist_ok=False)
    receipt(1, held, old_owner, 1, 3, 2, 0)
    case.grain(held, 3, ord("X"))
    case.grain(held, 4, ord("X") + 32)
    case.grain(held, 5, 0)
    refuse_takeover()
    exact(case.alpha(peer, ord("Q")), b"")
    assert case.head(peer) == (5, 16, 2, 6)
    receipt(2, peer, live_owner, 4, 5, 2, 1)
    case.check_alpha(peer, ord("Q"))
    assert case.choices(held) == old

    (tail_gate / "release").touch(exist_ok=False)
    receipt(3, held, old_owner, 4, 5, 1, 0)
    case.grain(held, 5, ord("Y"))
    assert case.choices(held) == old and record_identity() == original
    assert broker.poll() is None

    # Preserve the old owner's wire evidence; the next process needs its
    # own O_EXCL trace file. No member metadata or locks are edited here.
    (case.path / f"wire-{held}").rename(case.path / f"wire-{held}-previous")
    new_owner = case.mount(held, separate=True, prepaid=prepaid)
    replaced = record_identity()
    assert replaced[:2] != original[:2] and replaced[2] != original[2]
    assert case.head(held) == (4, 0, 3, 0)
    case.check_alpha(held, ord("A"), selected=False)
    exact(case.read(held, "beta"), b"C" * GRAIN)
    for grain, value in ((3, ord("X")), (4, ord("X") + 32), (5, ord("Y"))):
        case.grain(held, grain, value)
    exact(case.alpha(held, ord("W")), b"")
    assert case.head(held) == (5, 4, 3, 3)
    receipt(4, held, new_owner, 1, 3, 2, 1, epoch=3)
    case.check_wire(held, [2 * GRAIN])
    case.check_wire(peer, [2 * GRAIN, 2 * GRAIN])
    case.stop(held, new_owner)
    case.stop(peer, live_owner)
    for idx, value in ((held, ord("W")), (peer, ord("Q"))):
        selected = case.choices(idx)
        cold = case.mount(idx, writable=False)
        case.check_alpha(idx, value)
        exact(case.read(idx, "beta"), b"C" * GRAIN)
        for grain, original_byte in enumerate(b"ABC"):
            case.grain(idx, grain, original_byte)
        case.stop(idx, cold)
        assert case.choices(idx) == selected
    print(f"PASS held Pool {held}: peer publishes across owner death; takeover waits for both old providers", flush=True)


def prepaid_saturation(case, held, prepaid):
    assert prepaid
    peer = 1 - held
    case.lane("read")
    initial = case.choices(held)
    case.mount(held, valid=False, separate=True, prepaid=True, refusal=b"compact WRITE startup grant:")
    assert case.choices(held) == initial
    assert not (case.locks / case.ids[held][0]).exists()
    case.lane("write", held_pool=held, prepaid=True)
    lead = case.mount(held, separate=True, prepaid=True)
    guest = case.mount(peer, cut="before-witness", generation=5, separate=True, prepaid=True)
    exact(case.alpha(peer, ord("Z")), b"")
    assert case.head(peer) == (4, 15, 2, 3)
    before = case.choices(peer)
    (case.path / "arm").touch(exist_ok=False)
    alpha = case.alpha(peer, ord("Q"))
    until((case.path / "cut-ready").exists, "peer publisher did not park before the witness")

    # The worker returned success, but the one-job peer must still
    # charge its placement until publication completes.
    trace = case.path / "write.rows"
    wire = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))
    until(lambda: trace.stat().st_size >= 2 * wire["BROKER"].size, "pre-publication broker receipts missing")
    first, second = wire["broker_rows"](trace)
    check_width_receipt(first, case.ids[peer], guest.pid, 1, 3, 2, 1)
    check_width_receipt(second, case.ids[peer], guest.pid, 4, 5, 2, 1)
    case.grain(peer, 5, ord("Q"))
    case.grain(peer, 6, ord("q"))
    fails(case.write(peer, "beta", ord("U")), errno.EAGAIN)
    assert alpha.poll() is None and case.choices(peer) == before
    case.grain(peer, 7, 0)
    exact(case.alpha(held, ord("W")), b"")
    assert case.head(held) == (4, 15, 2, 3)
    case.check_alpha(held, ord("W"))
    assert alpha.poll() is None and case.choices(peer) == before
    until(lambda: trace.stat().st_size >= 3 * wire["BROKER"].size, "other Pool's broker receipt missing")
    one, two, leader = wire["broker_rows"](trace)
    assert (one, two) == (first, second)
    check_width_receipt(leader, case.ids[held], lead.pid, 1, 3, 2, 1)

    (case.path / "cut-release").touch(exist_ok=False)
    exact(alpha, b"")
    assert case.head(peer) == (5, 16, 2, 6)
    exact(case.write(peer, "beta", ord("Y")), b"")
    assert case.head(peer) == (6, 17, 2, 8)
    # The third body must not reclaim a still-live or retained grain.
    case.grain(peer, 7, ord("Y"))
    until(lambda: trace.stat().st_size >= 4 * wire["BROKER"].size, "prepaid saturation receipts missing")
    one, two, three, tail = wire["broker_rows"](trace)
    assert (one, two, three) == (first, second, leader)
    check_width_receipt(tail, case.ids[peer], guest.pid, 7, 7, 1, 1)
    case.check_wire(peer, [2 * GRAIN, 2 * GRAIN, GRAIN, GRAIN])
    case.stop(held, lead)
    case.stop(peer, guest)
    for idx, alpha_byte, beta_byte in ((held, ord("W"), b"C"), (peer, ord("Q"), b"Y")):
        cold = case.mount(idx, writable=False)
        case.check_alpha(idx, alpha_byte)
        exact(case.read(idx, "beta"), beta_byte * GRAIN)
        for grain, original in enumerate(b"ABC"):
            case.grain(idx, grain, original)
        case.stop(idx, cold)
    print(f"PASS held Pool {peer}: prepaid pressure refused after worker success and before selection", flush=True)


def prepaid_full_listener(case, held, prepaid):
    assert prepaid
    peer = 1 - held
    case.lane("read")
    broker = case.lane("write", held_pool=held, prepaid=True)
    lead, guest = (case.mount(idx, separate=True, prepaid=True) for idx in (held, peer))
    endpoint = case.sockets / "arena-write.sock"
    before = case.choices(peer)
    idle = []
    broker.send_signal(signal.SIGSTOP)

    def stopped():
        event = os.waitid(os.P_PID, broker.pid, os.WSTOPPED | os.WNOHANG)
        return event is not None and event.si_code == os.CLD_STOPPED

    try:
        until(stopped, "WRITE broker did not stop")
        for _ in range(64):
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET | socket.SOCK_NONBLOCK)
            idle.append(sock)
            error = sock.connect_ex(str(endpoint))
            if error == errno.EAGAIN:
                break
            assert error == 0, error
        else:
            raise AssertionError("WRITE backlog did not fill")
        assert len(idle) > 1
        fails(case.alpha(peer, ord("X")), errno.EAGAIN)
        assert guest.poll() is None and case.choices(peer) == before
        for grain in (3, 4):
            case.grain(peer, grain, 0)
        for idx in (held, peer):
            exact(case.read(idx, "beta"), b"C" * GRAIN)
    finally:
        for sock in idle:
            sock.close()
        broker.send_signal(signal.SIGCONT)

    # Wait until the dispatcher accepts and closes a fresh short packet.
    # Closing all idle clients did not itself join their queued sockets.
    def broker_drained():
        with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET | socket.SOCK_NONBLOCK) as probe:
            error = probe.connect_ex(str(endpoint))
            if error == errno.EAGAIN:
                return False
            assert error == 0, error
            probe.settimeout(3)
            assert probe.send(b"?") == 1
            assert probe.recv(1) == b""
            return True

    until(broker_drained, "WRITE backlog did not reopen")

    exact(case.alpha(peer, ord("Y")), b"")
    assert case.head(peer) == (4, 15, 2, 3)
    case.check_wire(peer, [2 * GRAIN, 2 * GRAIN])
    trace = case.path / "write.rows"
    wire = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))
    until(lambda: trace.stat().st_size >= wire["BROKER"].size, "retry receipt missing")
    row, = wire["broker_rows"](trace)
    check_width_receipt(row, case.ids[peer], guest.pid, 1, 3, 2, 1)
    case.stop(held, lead)
    case.stop(peer, guest)
    cold = case.mount(peer, writable=False)
    case.check_alpha(peer, ord("Y"))
    exact(case.read(peer, "beta"), b"C" * GRAIN)
    case.stop(peer, cold)
    print(f"PASS held Pool {peer}: full WRITE listener refuses before posting; retry keeps exact first birth",
          flush=True)


def check_acknowledged_write_after_owner_kill(case, idx, owner, value):
    selected = case.choices(idx)
    assert selected[0] == selected[1] == selected[2]
    case.kill(idx, owner)
    assert owner.returncode == -signal.SIGKILL
    assert case.choices(idx) == selected
    cold = case.mount(idx, writable=False)
    case.check_alpha(idx, value)
    exact(case.read(idx, "beta"), b"C" * GRAIN)
    for grain, original in enumerate(b"ABC"):
        case.grain(idx, grain, original)
    case.stop(idx, cold)
    assert case.choices(idx) == selected


def prepaid_publisher_after_broker_death(case, held, prepaid, *, damage=False):
    assert prepaid
    peer = 1 - held
    case.lane("read")
    broker = case.lane("write", held_pool=held, prepaid=True)
    owner = case.mount(held, cut="before-witness", generation=4, separate=True, prepaid=True)
    survivor = case.mount(peer, separate=True, prepaid=True)
    predecessor = case.choices(held)
    peer_before = case.choices(peer)
    assert case.head(held) == case.head(peer) == (3, 11, 2, 0)

    (case.path / "arm").touch(exist_ok=False)
    alpha = case.alpha(held, ord("X"))
    until((case.path / "cut-ready").exists, "publisher did not reach the witness after WRITE completion")
    trace = case.path / "write.rows"
    wire = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))
    until(lambda: trace.stat().st_size >= wire["BROKER"].size, "exact WRITE receipt missing before broker death")
    receipt, = wire["broker_rows"](trace)
    check_width_receipt(receipt, case.ids[held], owner.pid, 1, 3, 2, 1)
    case.grain(held, 3, ord("X"))
    case.grain(held, 4, ord("x"))
    assert alpha.poll() is None and case.choices(held) == predecessor

    assert broker.poll() is None
    broker.kill()
    assert broker.wait(timeout=4) == -signal.SIGKILL
    endpoint = case.sockets / "arena-write.sock"
    assert endpoint.is_socket()
    endpoint.unlink()
    assert alpha.poll() is None and case.choices(held) == predecessor
    exact(case.read(peer, "beta"), b"C" * GRAIN)

    # There is no WRITE broker to consult. Its prior success must not
    # substitute for reading and verifying the staged bytes.
    if damage:
        helpers["mutate"](case.members[held], DATA + 4 * GRAIN)
    (case.path / "cut-release").touch(exist_ok=False)
    if damage:
        fails(alpha, errno.EIO)
        observed = case.choices(held)
        assert observed[:2] == predecessor[:2] and observed[2] != predecessor[2]
        assert case.choices(peer) == peer_before
        case.stop(held, owner, clean=False)
        case.stop(peer, survivor)
        cold = case.mount(held, writable=False)
        case.check_alpha(held, ord("A"), selected=False)
        exact(case.read(held, "beta"), b"C" * GRAIN)
        case.stop(held, cold)
        assert case.choices(held) == observed and not endpoint.exists()
        print(f"PASS Pool {held}: damaged second grain refuses publication after broker death", flush=True)
        return

    exact(alpha, b"")
    assert not endpoint.exists() and owner.poll() is None
    assert case.head(held) == (4, 15, 2, 3)
    selected = case.choices(held)
    assert selected[0] == selected[1] == selected[2] and selected != predecessor
    case.check_alpha(held, ord("X"))

    # The same mount has no right to submit new work to a new broker.
    case.lane("write", held_pool=held, trace_file="replacement.rows", prepaid=True)
    fails(case.write(held, "beta", ord("U")), errno.EIO)
    assert (case.path / "replacement.rows").stat().st_size == 0
    assert case.choices(held) == selected and case.choices(peer) == peer_before
    case.grain(held, 5, 0)
    case.check_wire(held, [2 * GRAIN, GRAIN])
    check_acknowledged_write_after_owner_kill(case, held, owner, ord("X"))
    exact(case.read(peer, "beta"), b"C" * GRAIN)
    assert case.choices(peer) == peer_before
    case.stop(peer, survivor)
    print(f"PASS Pool {held}: acknowledged WRITE survives broker and owner death; stale grant refuses new work",
          flush=True)


def check_restart_receipts(rows, ids, held, new_pid, peer_pid, *, peer_epoch=2):
    first, second = rows
    assert new_pid != peer_pid
    check_width_receipt(first, ids[held], new_pid, 1, 3, 2, 1, epoch=3)
    check_width_receipt(second, ids[1 - held], peer_pid, 1, 3, 2, 1, epoch=peer_epoch)


def assert_write_broker_excluded(case, endpoint, held):
    trace = case.path / "excluded.rows"
    env = dict(os.environ, TIDEFS_COMPACT_QA_WRITE_TRACE=str(trace))
    env.pop("TIDEFS_COMPACT_QA_HOLD_UNREAD", None)
    diagnostic = b"compact WRITE broker already owns this socket directory"
    roster = (5, case.ids[held][0], case.ids[1 - held][0])
    for options in (("write-protected", *roster), ("write-prepaid", *roster), ("write", 2)):
        command, *args = options
        start = os.fstat(case.log.fileno()).st_size
        contender = case.launch("tidefs-compact-qa-media", command, case.sockets, case.locks, *args, env=env)
        assert contender.wait(timeout=4) != 0
        observed = os.pread(case.log.fileno(), 4096, start)
        assert diagnostic in observed, observed
        assert not endpoint.exists() and not trace.exists()


def queued_offer_restart(case, held, prepaid=False):
    peer = 1 - held
    unread = case.path / "unread"
    case.lane("read")
    old_broker = case.lane("write", held_pool=held, protected=True, hold_unread=unread, prepaid=prepaid)
    old_owner, live_owner = (case.mount(idx, separate=True, prepaid=prepaid) for idx in (held, peer))
    record = case.locks / case.ids[held][0]

    def record_identity():
        info = record.stat()
        return info.st_dev, info.st_ino, record.read_bytes()

    old_record = record_identity()
    old = case.choices(held)
    assert case.head(held) == case.head(peer) == (3, 11, 2, 0)
    unread.with_suffix(".arm").touch(exist_ok=False)
    writer = case.alpha(held, ord("X"))

    def marked():
        return unread.exists() and unread.read_bytes() == f"{old_owner.pid}\n".encode()

    until(marked, "old broker did not reach the exact owner's unread offer")
    assert writer.poll() is None
    case.check_wire(held, [2 * GRAIN])
    case.kill(held, old_owner)
    out, _ = writer.communicate(timeout=3)
    assert writer.returncode != 0 and out == b""

    # With no surviving sender or provider, the conflicting import lock
    # is evidence that the broker's unread packet retains custody.
    case.mount(held, valid=False, separate=True, refusal=b"still has delegated member I/O in flight")
    assert record_identity() == old_record and case.choices(held) == old
    assert (case.path / "write.rows").stat().st_size == 0
    for grain in (3, 4):
        case.grain(held, grain, 0)

    # Deliberately remove the name in this isolated case while the old
    # dispatcher still holds the unread connection. Neither variant may
    # treat the absent pathname as permission to open a second broker.
    endpoint = case.sockets / "arena-write.sock"
    assert endpoint.is_socket()
    endpoint.unlink()
    assert_write_broker_excluded(case, endpoint, held)
    case.mount(held, valid=False, separate=True, refusal=b"still has delegated member I/O in flight")
    assert record_identity() == old_record and case.choices(held) == old
    case.check_alpha(peer, ord("A"), selected=False)
    assert old_broker.poll() is None
    old_broker.kill()
    assert old_broker.wait(timeout=4) == -signal.SIGKILL
    broker = case.lane("write", held_pool=held, protected=True, trace_file="replacement.rows", prepaid=prepaid)
    assert broker.poll() is None
    assert (case.path / "write.rows").stat().st_size == 0
    assert record_identity() == old_record and case.choices(held) == old
    for grain in (3, 4):
        case.grain(held, grain, 0)

    (case.path / f"wire-{held}").rename(case.path / f"wire-{held}-previous")
    owner = case.mount(held, separate=True, prepaid=prepaid)
    replacement = record_identity()
    assert replacement[:2] != old_record[:2] and replacement[2] != old_record[2]
    assert case.head(held) == (4, 0, 3, 0)
    case.check_alpha(held, ord("A"), selected=False)
    exact(case.read(held, "beta"), b"C" * GRAIN)
    exact(case.alpha(held, ord("W")), b"")
    if prepaid:
        peer_before = case.choices(peer)
        fails(case.alpha(peer, ord("V")), errno.EIO)
        assert case.choices(peer) == peer_before
        for grain in (3, 4):
            case.grain(peer, grain, 0)
        case.check_wire(peer, [2 * GRAIN])
        case.stop(peer, live_owner, clean=False)
        (case.path / f"wire-{peer}").rename(case.path / f"wire-{peer}-previous")
        live_owner = case.mount(peer, separate=True, prepaid=True)
        assert case.head(peer) == (4, 0, 3, 0)
    exact(case.alpha(peer, ord("Z")), b"")
    assert case.head(held) == (5, 4, 3, 3)
    assert case.head(peer) == ((5, 4, 3, 3) if prepaid else (4, 15, 2, 3))
    case.check_wire(held, [2 * GRAIN])
    case.check_wire(peer, [2 * GRAIN])
    trace = case.path / "replacement.rows"
    wire = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))
    until(lambda: trace.stat().st_size >= 2 * wire["BROKER"].size, "replacement broker receipts missing")
    check_restart_receipts(wire["broker_rows"](trace), case.ids, held, owner.pid, live_owner.pid,
                           peer_epoch=3 if prepaid else 2)
    peer_selected = case.choices(peer)
    check_acknowledged_write_after_owner_kill(case, held, owner, ord("W"))
    exact(case.read(peer, "beta"), b"C" * GRAIN)
    assert case.choices(peer) == peer_selected
    check_acknowledged_write_after_owner_kill(case, peer, live_owner, ord("Z"))
    print(f"PASS held Pool {held}: unread offer fenced takeover until broker restart", flush=True)


def cut(case, stage, damage=False, fold=False):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0, cut=stage)
    if fold:
        for i in range(1, 8):
            exact(case.alpha(0, 64 + i), b"")
        assert case.head(0) == (10, 21, 2, 21)
    old = case.head(0)
    destination = 5 if fold else 3
    (case.path / "arm").touch()
    writer = case.alpha(0, ord("X"))
    until(lambda: (case.path / "cut-ready").exists(), f"missing {stage} publisher cut")
    assert writer.poll() is None
    exact(case.read(0, "beta"), b"C" * GRAIN)
    case.grain(0, destination, ord("X"))
    if case.pair:
        case.grain(0, destination + 1, ord("X") + 32)
        case.check_wire(0, [2 * GRAIN] * (8 if fold else 1))
    frames = case.choices(0)
    assert (frames[0] != frames[1]) == (stage == "one-normal")
    if stage == "before-witness":
        assert frames[0] == frames[2] and case.head(0) == old
        if damage:
            # The worker already returned Done. Damage the exact prepared
            # grain while the publisher is held before the witness barrier.
            helpers["mutate"](case.members[0], DATA + (destination + int(case.pair)) * GRAIN)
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
    successor = stage == "one-normal"
    recovered = ord("X") if successor else 71 if fold else ord("A")
    case.check_alpha(0, recovered, selected=successor or fold)
    for i, orig in enumerate(b"ABC"):
        case.grain(0, i, orig)
    case.stop(0, owner)
    if damage:
        body = "second body" if case.pair else "body"
        print(f"PASS post-receipt {body} damage refuses selection before moving either normal", flush=True)
    else:
        kind = "checkpoint" if fold else "delta"
        print(f"PASS {stage} {kind} cut: exact {'successor' if successor else 'predecessor'} on open", flush=True)



def short_second(case):
    case.lane("read")
    case.lane("write", stage="short-second")
    owner = case.mount(0)
    before = case.choices(0)
    (case.path / "arm").touch()
    fails(case.write(0, "alpha", 0xc1, 2 * GRAIN, right=0xc2), errno.EIO)
    case.check_wire(0, [2 * GRAIN])
    case.grain(0, 3, 0xc1)
    if case.writeback:
        assert not (case.path / "hints").exists(), "hint issued for incomplete pair"
    with case.members[0].open("rb", buffering=0) as f:
        assert os.pread(f.fileno(), GRAIN, DATA + 4 * GRAIN) == b"\xc2" * (GRAIN // 2) + bytes(GRAIN // 2)
    assert case.choices(0) == before
    case.stop(0, owner, clean=False)
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("A"), selected=False)
    case.stop(0, owner)
    print("PASS short second body then EIO leaves both old alpha grains selected", flush=True)

def lost_terminal(case):
    case.lane("read")
    worker = case.lane("write", hold=True)
    owner = case.mount(0)
    old = case.head(0)
    writer = case.alpha(0, ord("X"))
    until(lambda: (case.path / "started").exists(), "WRITE not admitted before service death")
    worker.kill()
    assert worker.wait(timeout=4) != 0
    fails(writer, errno.EIO)
    assert owner.poll() is None
    fails(case.read(0, "beta"), errno.EIO)
    fails(case.write(0, "beta", ord("Y")), errno.EIO)
    assert case.head(0) == old
    case.grain(0, 3, 0)
    if case.pair:
        case.grain(0, 4, 0)
        case.check_wire(0, [2 * GRAIN, GRAIN])
    case.stop(0, owner, clean=False)
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("A"), selected=False)
    case.stop(0, owner)
    print(f"PASS admitted {'pair ' if case.pair else ''}WRITE socket EOF fences live owner; reopen keeps old selection", flush=True)



def overlap(case, cut=None, generation=None, die=False, lost=False):
    case.lane("read")
    # Hold the first body unless the first publisher is the intended gate.
    body_gate = generation != 4
    worker = case.lane("write", hold=body_gate)
    owner = case.mount(0, cut=cut, generation=generation)
    old = case.head(0)
    if cut:
        (case.path / "arm").touch()
    alpha = case.alpha(0, ord("X"))
    gate = "started" if body_gate else "cut-ready"
    until(lambda: (case.path / gate).exists(), "missing first flight gate")
    beta = case.write(0, "beta", ord("Y"))
    until(lambda: case.physical(0, 5) == b"Y" * GRAIN or beta.poll() is not None,
          "disjoint beta never staged")
    case.grain(0, 5, ord("Y"))
    assert alpha.poll() is None and beta.poll() is None
    # The complete second body is unreachable; neither original body is free.
    for i, original in enumerate(b"ABC"):
        case.grain(0, i, original)
    if body_gate:
        assert case.head(0) == old
        case.grain(0, 3, 0)
        case.grain(0, 4, 0)
    else:
        case.grain(0, 3, ord("X"))
        case.grain(0, 4, ord("X") + 32)
    case.check_wire(0, [2 * GRAIN, GRAIN])
    if lost:
        worker.kill()
        worker.wait(timeout=4)
        fails(alpha, errno.EIO)
        fails(beta, errno.EIO)
        assert owner.poll() is None
        fails(case.read(0, "alpha"), errno.EIO)
        case.stop(0, owner, clean=False)
        newer_alpha, newer_beta = False, False
    elif die:
        if generation == 5:
            (case.path / "release").touch()
            exact(alpha, b"")
            until(lambda: (case.path / "cut-ready").exists(), "missing second publication cut")
            assert beta.poll() is None
        frames = case.choices(0)
        assert (frames[0] != frames[1]) == (cut == "one-normal")
        case.kill(0, owner)
        for write in (alpha, beta):
            if write.returncode is None:
                write.communicate(timeout=4)
                assert write.returncode != 0
        newer_alpha = generation == 5 or cut == "one-normal"
        newer_beta = generation == 5 and cut == "one-normal"
    else:
        (case.path / ("release" if body_gate else "cut-release")).touch()
        if cut:
            (case.path / "arm").unlink()
        exact(alpha, b"")
        exact(beta, b"")
        assert case.head(0) == (5, 16, 2, 5)
        case.stop(0, owner)
        newer_alpha, newer_beta = True, True
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("X" if newer_alpha else "A"), selected=newer_alpha)
    exact(case.read(0, "beta"), (b"Y" if newer_beta else b"C") * GRAIN)
    for i, original in enumerate(b"ABC"):
        case.grain(0, i, original)
    case.stop(0, owner)
    label = "lost terminal" if lost else f"generation {generation} {cut}" if die else f"held {'body' if body_gate else 'publisher'}"
    print(f"PASS overlap {label}: cold alpha {'new' if newer_alpha else 'old'}, beta {'new' if newer_beta else 'old'}", flush=True)


SYNC_OR_CLOSE = """
import os, sys
try:
    fd = os.open(sys.argv[1], os.O_RDWR)
    if sys.argv[2] == "sync":
        os.fsync(fd)
        os._exit(0)
    os.close(fd)
except OSError as e:
    print(e.errno, file=sys.stderr)
    sys.exit(1)
"""


def sync_waiters(case, outcome):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0, cut="witness-sync", generation=4)
    old = case.choices(0)
    (case.path / "arm").touch()
    writer = case.alpha(0, ord("X"))
    until(lambda: (case.path / "cut-ready").exists(), "missing first barrier gate")
    a, b, witness = case.choices(0)
    assert [a, b] == old[:2] and witness != old[2]
    wire = case.path / "wire-0"

    def submit(op, name="alpha"):
        kind = "S" if op == "sync" else "F"
        prior = sum(row.startswith(kind + " ") for row in wire.read_text().splitlines())
        process = case.child(SYNC_OR_CLOSE, case.targets[0] / name, op)
        until(lambda: sum(row.startswith(kind + " ") for row in wire.read_text().splitlines()) > prior,
              f"missing FUSE {kind} for {name}")
        return process

    first_close = submit("close")
    if outcome == "baseline":
        fails(submit("close"), errno.EAGAIN)
        waiters = [first_close]
    else:
        waiters = [first_close] + [submit("close") for _ in range(7)]
        fails(submit("close"), errno.EAGAIN)
    exact(submit("sync", "beta"), b"")
    exact(submit("close", "beta"), b"")
    exact(case.read(0, "beta"), b"C" * GRAIN)
    assert all(process.poll() is None for process in [writer, *waiters])
    assert case.choices(0) == [a, b, witness]
    if outcome == "kill":
        case.kill(0, owner)
        for process in [writer, *waiters]:
            _, err = process.communicate(timeout=4)
            assert process.returncode != 0, err
    else:
        if outcome == "error":
            (case.path / "cut-fail").touch()
        (case.path / "cut-release").touch()
        for process in [writer, *waiters]:
            if outcome == "error":
                fails(process, errno.EIO)
            else:
                exact(process, b"")
        if outcome != "error":
            assert case.head(0)[0] == 4
        case.stop(0, owner, clean=outcome != "error")
    selected = outcome in ("success", "baseline")
    frames = case.choices(0)
    assert frames == ([witness] * 3 if selected else [a, b, witness])
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("X" if selected else "A"), selected=selected)
    exact(case.read(0, "beta"), b"C" * GRAIN)
    case.stop(0, owner)
    print(f"PASS sync waiters {outcome}: {len(waiters)} retained; cold {'new' if selected else 'old'}", flush=True)


def reopen_barrier_error(case, stage):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0, cut=stage, generation=4)
    old = case.choices(0)[0]
    (case.path / "arm").touch()
    writer = case.alpha(0, ord("X"))
    until(lambda: (case.path / "cut-ready").exists(), f"missing {stage} call")
    assert writer.poll() is None
    case.grain(0, 3, ord("X"))
    case.grain(0, 4, ord("X") + 32)
    a, b, w = case.choices(0)
    assert a == b and w != old
    successor = stage == "normal-sync"
    assert a == (w if successor else old)
    (case.path / "cut-fail").touch()
    (case.path / "cut-release").touch()
    fails(writer, errno.EIO)
    fails(case.read(0, "beta"), errno.EIO)
    case.stop(0, owner, clean=False)
    assert case.choices(0) == [a, b, w]
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("X" if successor else "A"), selected=successor)
    exact(case.read(0, "beta"), b"C" * GRAIN)
    case.stop(0, owner)
    print(f"PASS {stage} EIO fences; reopen selects {'new' if successor else 'old'} pair", flush=True)


def corrupt_selected(case):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0, cut="one-normal", generation=4)
    old = case.choices(0)[0]
    (case.path / "arm").touch()
    writer = case.alpha(0, ord("X"))
    until(lambda: (case.path / "cut-ready").exists(), "missing selecting copy")
    new, previous, witness = case.choices(0)
    assert previous == old and new == witness and new != old
    case.kill(0, owner)
    writer.communicate(timeout=4)
    assert writer.returncode != 0
    before = case.physical(0, 4)
    assert before == bytes([ord("X") + 32]) * GRAIN
    helpers["mutate"](case.members[0], DATA + 4 * GRAIN)
    case.mount(0, writable=False, valid=False)
    case.mount(0, valid=False)
    assert case.choices(0) == [new, previous, witness]
    # The predecessor is intact. Damage to the selected successor did not
    # authorize even the writable import to repair toward that predecessor.
    case.grain(0, 0, ord("A"))
    case.grain(0, 1, ord("B"))
    helpers["mutate"](case.members[0], DATA + 4 * GRAIN)
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("X"))
    case.stop(0, owner)
    print("PASS selected successor damage refuses both opens; no predecessor fallback", flush=True)


def stale_witness(case):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0)
    older = case.choices(0)[2]
    exact(case.alpha(0, ord("X")), b"")
    recent = case.choices(0)[2]
    exact(case.alpha(0, ord("Y")), b"")
    newest = case.choices(0)[2]
    assert older != recent != newest
    case.stop(0, owner)

    def write_witness(frame):
        with case.members[0].open("r+b", buffering=0) as f:
            assert os.pwrite(f.fileno(), frame, SELECTOR[2]) == len(frame)
            os.fsync(f.fileno())

    write_witness(older)
    case.mount(0, writable=False, valid=False)
    assert case.choices(0) == [newest, newest, older]
    write_witness(recent)
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("Y"))
    case.stop(0, owner)
    assert case.choices(0) == [newest, newest, recent]
    print("PASS stale authenticated witness refuses a gap; adjacent predecessor leaves winner intact", flush=True)


def damage_metadata(case, target):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0, cut="before-witness")
    if target == "fold-leaf":
        for i in range(1, 8):
            exact(case.alpha(0, 64 + i), b"")
    elif target == "prior-delta":
        exact(case.alpha(0, ord("W")), b"")
    old = case.head(0)
    bank = old[1] // 11 * 11
    slot = {"new-delta": bank + 4, "prior-delta": bank + 4,
            "checkpoint": bank + 1, "retained": 22,
            "fold-leaf": 11 - bank + 3}[target]
    offset = (1 << 20) + slot * 4096
    before = case.choices(0)
    (case.path / "arm").touch()
    writer = case.alpha(0, ord("X"))
    until(lambda: (case.path / "cut-ready").exists(), f"missing prepared {target} cut")
    assert writer.poll() is None
    helpers["mutate"](case.members[0], offset)
    (case.path / "cut-release").touch()
    fails(writer, errno.EIO)
    assert case.choices(0)[:2] == before[:2]
    assert case.choices(0)[2] != before[2]
    case.stop(0, owner, clean=False)
    bad_predecessor = target in ("prior-delta", "checkpoint", "retained")
    if bad_predecessor:
        case.mount(0, writable=False, valid=False)
    helpers["mutate"](case.members[0], offset)
    owner = case.mount(0, writable=False)
    old_byte = 71 if target == "fold-leaf" else ord("W" if target == "prior-delta" else "A")
    case.check_alpha(0, old_byte, selected=target in ("fold-leaf", "prior-delta"))
    case.stop(0, owner)
    print(f"PASS {target} metadata damage refuses before either normal moves", flush=True)


def stale_import_owner(case):
    case.lane("read")
    case.lane("write")
    owner = case.mount(0)
    exact(case.alpha(0, ord("W")), b"")
    before = case.choices(0)
    record = case.locks / case.ids[0][0]
    exact_record = record.read_bytes()
    pid, start, *scope = exact_record.split()
    assert int(pid) == owner.pid and len(scope) == 3
    bad_record = b" ".join((pid, str(int(start) + 1).encode(), *scope)) + b"\n"
    # Keep the same inode and process. Only the recorded start is stale.
    # The first WRITE proved that this peer was previously accepted.
    record.write_bytes(bad_record)
    try:
        fails(case.alpha(0, ord("X")), errno.EIO)
        assert case.choices(0) == before
        case.grain(0, 5, 0)
        case.grain(0, 6, 0)
    finally:
        record.write_bytes(exact_record)
    case.stop(0, owner, clean=False)
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("W"))
    case.stop(0, owner)
    print("PASS WRITE broker rechecks the owner start after prior success; exact old bytes reopen", flush=True)


def writeback_hint(case, fail):
    case.lane("read")
    case.lane("write", hint_error=fail)
    stage = "normal-stable" if fail else "before-witness"
    owner = case.mount(0, cut=stage)
    old = case.choices(0)
    (case.path / "arm").touch()
    writer = case.alpha(0, ord("X"))
    until(lambda: (case.path / "cut-ready").exists(), f"missing {stage} cut after the hint")
    assert writer.poll() is None
    assert (case.path / "hints").read_text().splitlines() == [f"{DATA + 3 * GRAIN} {2 * GRAIN} 2"]
    case.grain(0, 3, ord("X"))
    case.grain(0, 4, ord("X") + 32)
    if fail:
        assert all(a != b for a, b in zip(case.choices(0), old))
        (case.path / "cut-release").touch()
        exact(writer, b"")
        case.kill(0, owner)
    else:
        assert case.choices(0) == old
        case.kill(0, owner)
        writer.communicate(timeout=4)
        assert writer.returncode != 0
    owner = case.mount(0, writable=False)
    case.check_alpha(0, ord("X" if fail else "A"), selected=fail)
    for i, orig in enumerate(b"ABC"):
        case.grain(0, i, orig)
    case.stop(0, owner)
    print(f"PASS writeback {'EIO still requires normal sync' if fail else 'cannot authorize selection'}", flush=True)


def checkpoint_group(case, stage):
    case.lane("read")
    blocked = case.path / "held-tail" if stage == "head-only" else None
    if blocked is not None:
        blocked.mkdir()
    case.lane("write", hold=True, hold_tail=blocked)
    separate = stage == "separate-normal"
    cut_stage = {
        "damage": "before-witness",
        "single": "before-witness",
        "selected-damage": "one-normal",
        "reuse": "normal-stable",
        "head-only": "normal-stable",
        "separate-normal": "one-normal",
    }.get(stage, stage)
    owner = case.mount(0, cut=cut_stage, generation=4, separate=separate)
    old = case.choices(0)
    (case.path / "arm").touch()
    alpha = case.alpha(0, ord("X"))
    until(lambda: (case.path / "started").exists(), "missing first placement gate")
    beta = None
    if stage != "single":
        beta = case.write(0, "beta", ord("Y"))
        if blocked is not None:
            until((blocked / "started").exists, "tail was not admitted before head released")
            case.grain(0, 5, 0)
        else:
            broker = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))
            rows = case.path / "write.rows"
            until(lambda: rows.exists() and rows.stat().st_size >= broker["BROKER"].size,
                  "tail did not finish before head")
            row, = broker["broker_rows"](rows)
            assert row[:7] == (*map(bytes.fromhex, case.ids[0][:2]), owner.pid, 4, 2, 4, 5)
            assert (row[7], row[13]) == (1, 1), row
            case.grain(0, 5, ord("Y"))
        assert beta.poll() is None
        assert case.choices(0) == old
    (case.path / "release").touch()
    until(lambda: (case.path / "cut-ready").exists(), f"missing group {stage} cut")
    assert alpha.poll() is None and (beta is None or beta.poll() is None)
    case.grain(0, 3, ord("X"))
    case.grain(0, 4, ord("X") + 32)
    case.check_wire(0, [2 * GRAIN] if beta is None else [2 * GRAIN, GRAIN])
    first, second, witness = before = case.choices(0)
    if cut_stage == "before-witness":
        assert before == old
    else:
        expected = (4, 15, 2, 3) if separate or blocked is not None else (4, 0, 2, 5)
        assert struct.unpack_from("<QQQQ", witness, 40) == expected
        if stage in ("witness", "witness-sync"):
            assert (first, second) == tuple(old[:2])
        elif cut_stage == "one-normal":
            assert first == witness and second == old[1]
        else:
            assert before == [witness] * 3
    if blocked is not None:
        (case.path / "cut-release").touch()
        exact(alpha, b"")
        assert beta.poll() is None
        case.grain(0, 5, 0)
        assert case.head(0) == (4, 15, 2, 3)
        case.check_alpha(0, ord("X"))
        (blocked / "release").touch()
        exact(beta, b"")
        assert case.head(0) == (5, 16, 2, 5)
        case.stop(0, owner)
    elif stage == "damage":
        helpers["mutate"](case.members[0], DATA + 5 * GRAIN)
        (case.path / "cut-release").touch()
        fails(alpha, errno.EIO)
        fails(beta, errno.EIO)
        assert case.choices(0)[:2] == old[:2]
        case.stop(0, owner, clean=False)
    elif stage in ("witness-sync", "normal-sync"):
        (case.path / "cut-fail").touch()
        (case.path / "cut-release").touch()
        fails(alpha, errno.EIO)
        fails(beta, errno.EIO)
        assert case.choices(0) == before
        case.stop(0, owner, clean=False)
    elif stage in ("normal-stable", "single", "reuse"):
        (case.path / "cut-release").touch()
        exact(alpha, b"")
        if beta is None:
            assert case.head(0) == (4, 15, 2, 3)
        else:
            exact(beta, b"")
            assert case.head(0) == (4, 0, 2, 5)
        if stage == "reuse":
            (case.path / "arm").unlink()
            for i, byte in enumerate(b"LMNOPQRST", start=1):
                exact(case.alpha(0, byte), b"")
                n = i % 8
                bank = 11 * ((i // 8) % 2)
                assert case.head(0) == (4 + i, bank + (n + 3 if n else 0), 2, 5 + 3 * i)
            case.stop(0, owner)
        else:
            case.kill(0, owner)
    else:
        case.kill(0, owner)
        for writer in (alpha, beta):
            writer.communicate(timeout=4)
            assert writer.returncode != 0
        if stage == "selected-damage":
            offset = DATA + 5 * GRAIN
            case.grain(0, 5, ord("Y"))
            helpers["mutate"](case.members[0], offset)
            case.mount(0, writable=False, valid=False, refusal=b"compact selection: UnverifiedClosure")
            case.mount(0, valid=False, refusal=b"compact handoff: UnverifiedClosure")
            assert case.choices(0) == before
            helpers["mutate"](case.members[0], offset)
    owner = case.mount(0, writable=False)
    # For normal-sync EIO the kernel keeps both newly written normals.
    # This process-cut result says nothing about which bytes survive power loss.
    committed = stage in ("one-normal", "normal-stable", "normal-sync", "selected-damage", "reuse", "head-only")
    alpha_new = committed or stage in ("single", "separate-normal")
    byte = ord("T") if stage == "reuse" else ord("X" if alpha_new else "A")
    case.check_alpha(0, byte, selected=alpha_new)
    exact(case.read(0, "beta"), (b"Y" if committed else b"C") * GRAIN)
    for i, orig in enumerate(b"ABC"):
        case.grain(0, i, orig)
    case.stop(0, owner)
    print(f"PASS checkpoint group {stage}: cold alpha {'new' if alpha_new else 'old'}, "
          f"beta {'new' if committed else 'old'}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    parser.add_argument("--pair", action="store_true", help="exercise one two-grain host job per WRITE")
    parser.add_argument("--overlap", action="store_true", help="exercise ordered same-Pool body overlap")
    parser.add_argument("--authority", action="store_true", help="exercise failed barriers and exact cold authority")
    parser.add_argument("--closure", action="store_true", help="damage old and new metadata before selection")
    parser.add_argument("--write-trace", action="store_true", help="validate broker rows with the held pair fixture")
    parser.add_argument("--writeback", action="store_true", help="exercise advisory staged-body writeback")
    parser.add_argument("--group", action="store_true", help="exercise one checkpoint for two ready writes")
    peer = parser.add_mutually_exclusive_group()
    peer.add_argument("--peer-width", action="store_true", help="exercise unreserved cross-Pool WRITE contention")
    peer.add_argument("--protected-width", action="store_true", help="exercise the fixed cross-Pool WRITE reserves")
    peer.add_argument("--protected-owner-death", action="store_true", help="exercise reserved WRITE across owner death")
    peer.add_argument("--queued-offer-restart", action="store_true", help="exercise pre-receive custody across broker restart")
    peer.add_argument("--prepaid", action="store_true", help="exercise startup grants through saturation and restart")
    parser.add_argument("--sync-waiters", choices=("baseline", "candidate"), help="exercise held FUSE FLUSH and unrelated fsync")
    args = parser.parse_args()
    width_trial = any((args.peer_width, args.protected_width, args.protected_owner_death,
                       args.queued_offer_restart, args.prepaid))
    if width_trial and any((args.overlap, args.authority, args.closure, args.write_trace, args.writeback, args.group)):
        parser.error("width trial selects its own cases")
    if args.group and any((args.overlap, args.authority, args.closure, args.write_trace, args.writeback)):
        parser.error("--group selects its own cases")
    if args.writeback and any((args.overlap, args.authority, args.closure, args.write_trace)):
        parser.error("--writeback selects its own cases")
    if args.write_trace and any((args.overlap, args.authority, args.closure)):
        parser.error("--write-trace runs only the pair progress fixture")
    if sum((args.overlap, args.authority, args.closure)) > 1:
        parser.error("--authority, --closure and --overlap select different runs")
    if any((args.overlap, args.authority, args.closure, args.write_trace, args.writeback, args.group, width_trial)):
        args.pair = True
    if args.sync_waiters:
        if any((args.overlap, args.authority, args.closure, args.write_trace, args.writeback, args.group, width_trial)):
            parser.error("--sync-waiters selects its own cases")
        args.pair = True
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    with tempfile.TemporaryDirectory(prefix="compact-write-") as temp:
        directory = pathlib.Path(temp)
        shim = directory / "cut.so"
        wire = directory / "wire.so"
        if args.pair:
            sp.run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC", "-o", wire,
                    pathlib.Path(__file__).with_name("write-flags.c"), "-ldl"], check=True, timeout=15)
        sp.run(["cc", "-shared", "-fPIC", "-o", shim, pathlib.Path(__file__).with_name("cut.c"), "-ldl"], check=True, timeout=15)
        entries = ["progress", "before-witness", "witness", "one-normal", "staged-damage", "lost-terminal"]
        if args.pair:
            entries.extend(("last-worker", "short-second", "fold-witness", "fold-one-normal"))
        if args.overlap:
            entries = ("held-body", "held-publisher", "first-witness", "first-normal", "second-witness", "second-normal", "first-eof")
        if args.authority:
            entries = ("witness-sync", "normal-sync", "corrupt-selected", "stale-witness")
        if args.closure:
            entries = ("new-delta", "prior-delta", "checkpoint", "retained", "fold-leaf")
        if args.write_trace:
            entries = ("progress", "stale-import-owner")
        if args.writeback:
            entries = ("hint-before-witness", "hint-error", "short-second", "staged-damage", "witness", "one-normal")
        if args.group:
            entries = ("single", "head-only", "separate-normal", "before-witness", "witness", "one-normal",
                       "normal-stable", "damage", "witness-sync", "normal-sync", "selected-damage", "reuse")
        if width_trial:
            entries = ("hold-a", "hold-b")
        if args.prepaid:
            prepaid_cases = {"saturation": prepaid_saturation, "backlog": prepaid_full_listener,
                             "turnover": protected_owner_death, "restart": queued_offer_restart,
                             "publisher": prepaid_publisher_after_broker_death,
                             "damage": partial(prepaid_publisher_after_broker_death, damage=True)}
            entries = tuple(f"{mode}-{role}" for mode in prepaid_cases for role in ("a", "b"))
        if args.sync_waiters:
            entries = ("baseline",) if args.sync_waiters == "baseline" else ("success", "error", "kill")
        for entry in entries:
            scratch = directory / entry
            scratch.mkdir()
            case = Case(scratch, args.bin_dir.resolve(), shim, wire, args.pair,
                        args.overlap or width_trial, args.write_trace or width_trial, args.writeback, args.group,
                        third_pool=args.protected_width)
            try:
                if args.sync_waiters:
                    sync_waiters(case, entry)
                elif args.prepaid:
                    mode, role = entry.split("-")
                    prepaid_cases[mode](case, held=int(role == "b"), prepaid=True)
                elif args.queued_offer_restart:
                    queued_offer_restart(case, held=int(entry == "hold-b"))
                elif args.protected_owner_death:
                    protected_owner_death(case, held=int(entry == "hold-b"))
                elif width_trial:
                    peer_width(case, held=int(entry == "hold-b"), protected=args.protected_width)
                elif args.group:
                    checkpoint_group(case, entry)
                elif args.closure:
                    damage_metadata(case, entry)
                elif args.authority:
                    if entry.endswith("-sync"):
                        reopen_barrier_error(case, entry)
                    elif entry == "corrupt-selected":
                        corrupt_selected(case)
                    else:
                        stale_witness(case)
                elif args.overlap:
                    if entry == "held-body":
                        overlap(case)
                    elif entry == "held-publisher":
                        overlap(case, "before-witness", 4)
                    elif entry == "first-eof":
                        overlap(case, lost=True)
                    else:
                        stage = "witness" if entry.endswith("witness") else "one-normal"
                        overlap(case, stage, 4 if entry.startswith("first-") else 5, die=True)
                elif entry.startswith("hint-"):
                    writeback_hint(case, fail=entry == "hint-error")
                elif entry == "progress":
                    progress(case)
                elif entry == "stale-import-owner":
                    stale_import_owner(case)
                elif entry == "last-worker":
                    last_worker(case)
                elif entry == "short-second":
                    short_second(case)
                elif entry.startswith("fold-"):
                    cut(case, entry[5:], fold=True)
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
