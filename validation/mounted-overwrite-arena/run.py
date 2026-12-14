#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run only on the disposable Linux QA host, against the three candidate binaries."""

import argparse
import concurrent.futures
import errno
import fcntl
import mmap
import os
import pathlib
import signal
import subprocess
import tempfile
import threading
import time

GRAIN = 128 * 1024
KEY = bytes([0x44]) * 32
FRAME = 4096
ARENA = 1 << 20
DATA = 65 << 20
COPIES = (282_624, 286_720, 290_816)


def word(data, offset):
    return int.from_bytes(data[offset:offset + 8], "little")


def selected_offsets(member):
    # Fault targeting only, for the four-grain seed whose trees are leaves.
    # The mounted Rust recovery code, not this decoder, verifies authority.
    copies = [pread(member, offset, FRAME) for offset in COPIES]
    assert copies[0] == copies[1] == copies[2] and copies[0][:8] == b"TIDERNG1"
    root = pread(member, ARENA + word(copies[0], 48) * FRAME, FRAME)
    assert root[64:72] == b"TIDAROT1"
    namespace = ARENA + word(root, 64 + 104) * FRAME
    logical = ARENA + word(root, 64 + 160 + 64) * FRAME
    retirement = ARENA + word(root, 64 + 160 + 3 * 64) * FRAME
    leaf = pread(member, logical, FRAME)
    assert leaf[64:72] == bytes((1, 0, 1, 0, 0, 0, 2, 0))
    row = leaf[128:216]
    assert [word(row, x) for x in (0, 8, 16)] == [2, 1, 0]
    grain = word(row, 24)
    assert grain < 4 and word(row, 48) == GRAIN
    return namespace, retirement, DATA + grain * GRAIN, (grain, word(row, 32), word(row, 40))


def allocation_state(member, selector, grain):
    # Only for the small disposable fixture's single physical-map leaf.
    root = pread(member, ARENA + word(selector, 48) * FRAME, FRAME)
    assert root[64:72] == b"TIDAROT1"
    offset = ARENA + word(root, 64 + 160 + 2 * 64) * FRAME
    leaf = pread(member, offset, FRAME)
    assert leaf[64:70] == bytes((1, 0, 2, 0, 0, 0))
    row = leaf[128 + grain * 48:176 + grain * 48]
    assert word(row, 0) == grain
    return word(row, 8)


def replace_byte(member, offset, byte=None):
    fd = os.open(member, os.O_RDWR)
    try:
        previous = os.pread(fd, 1, offset)
        assert len(previous) == 1
        assert os.pwrite(fd, byte if byte is not None else bytes([previous[0] ^ 0x80]), offset) == 1
        os.fsync(fd)
        return previous
    finally:
        os.close(fd)


def expect_io(error_numbers, action):
    try:
        action()
    except OSError as error:
        assert error.errno in error_numbers, error
    else:
        raise AssertionError("operation unexpectedly succeeded")


def owner_socket_count(owner):
    sockets = 0
    for child in pathlib.Path(f"/proc/{owner.pid}/fd").iterdir():
        try:
            sockets += os.readlink(child).startswith("socket:[")
        except FileNotFoundError:
            continue
    return sockets


def until(predicate, description):
    stop = time.monotonic() + 6
    while not predicate():
        if time.monotonic() >= stop:
            raise AssertionError(f"timed out waiting for {description}")
        time.sleep(0.01)


def pread(path, offset, size):
    fd = os.open(path, os.O_RDONLY)
    try:
        return os.pread(fd, size, offset)
    finally:
        os.close(fd)


def sync_file(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def overwrite(path, byte, started=None):
    fd = os.open(path, os.O_RDWR)
    try:
        # A grain spans exactly 32 kernel pages only with a page-aligned
        # source. Keep that alignment in the qualification workload.
        with mmap.mmap(-1, GRAIN) as body:
            body[:] = bytes([byte]) * GRAIN
            if started:
                started.set()
            assert os.pwrite(fd, body, 0) == GRAIN
        os.fsync(fd)
    finally:
        os.close(fd)


def run(binaries, scratch, write_contract=False, live_write=False, row_baseline=None, wide_wire=False, wide_commit=False, mixed_admission=None, split_post=False, whole_post=False):
    sockets, locks = (scratch / name for name in ("sockets", "locks"))
    sockets.mkdir(mode=0o700)
    locks.mkdir(mode=0o700)
    children = []
    mounted = []

    def spawn(program, args, stdin=None, title=None, stderr=None, env=None):
        executable = binaries / program
        proc = subprocess.Popen([title or str(executable), *map(str, args)],
                                executable=executable,
                                stdin=subprocess.PIPE if stdin is not None else None,
                                stderr=stderr, env=env)
        children.append(proc)
        if stdin is not None:
            with proc.stdin:
                proc.stdin.write(stdin)
            proc.stdin = None
        return proc

    def start_mount(member, target, name, pool, dev, dataset, stderr=None, env=None):
        return spawn("tidefs-arena-mount", [member, target, locks, sockets, name, pool, dev, dataset],
                     KEY, f"tidefsd {name}", stderr=stderr, env=env)

    def mount(*spec, env=None):
        _, target, name, *_ = spec
        owner = start_mount(*spec, env=env)
        mounted.append(target)
        until(lambda: os.path.ismount(target) or owner.poll() is not None, f"mount {name}")
        assert owner.poll() is None
        args = pathlib.Path(f"/proc/{owner.pid}/cmdline").read_bytes().split(b"\0")
        assert args[0] == f"tidefsd {name}".encode()
        return owner

    def unmount(target, owner):
        subprocess.run(["umount", str(target)], check=True, timeout=6)
        assert owner.wait(timeout=6) == 0
        mounted.remove(target)

    def kill_owner(target, owner):
        owner.kill()
        assert owner.wait(timeout=6) == -signal.SIGKILL
        subprocess.run(["umount", "-l", str(target)], check=True, timeout=6)
        mounted.remove(target)

    def refuse_mount(spec, reason):
        owner = start_mount(*spec, stderr=subprocess.PIPE)
        _, errors = owner.communicate(timeout=6)
        assert owner.returncode != 0 and reason in errors, errors
        assert not os.path.ismount(spec[1])

    def expect_pending(owner, idle_sockets, job):
        until(lambda: owner_socket_count(owner) > idle_sockets or job.done(), "posted WRITE socket")
        assert not job.done(), f"WRITE settled before it posted: {job.exception()!r}"

    def wire_shim():
        shim = scratch / "flags.so"
        subprocess.run(["cc", "-std=gnu11", "-Werror", "-Wall", "-Wextra", "-shared", "-fPIC",
                        "-o", shim, pathlib.Path(__file__).with_name("write-flags.c"), "-ldl"],
                       check=True, timeout=6)
        return shim

    def check_write_contract():
        shim, events = wire_shim(), scratch / "flags.log"
        member, target = scratch / "flags-member", scratch / "flags-mount"
        target.mkdir()
        ids = ("a1" * 16, "a2" * 16, "a3" * 16)
        name = "arena-qa-write-flags"
        subprocess.run([binaries / "tidefs-arena-seed", member, name, *ids, "4"],
                       input=KEY, check=True, timeout=6)
        spec = member, target, name, *ids
        env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_WRITE_FLAGS=str(events))
        owner = mount(*spec, env=env)
        path = target / "alpha"

        def rows():
            return [(op, int(fh), int(flags), int(wf)) for op, fh, flags, wf in
                    [line.split()[:4] for line in events.read_text().splitlines() if not line.startswith("INIT ")]]

        cases = (("ordinary", 0, 0, 0, (1, 0)),
                 ("open-dsync", os.O_DSYNC, 0, os.O_DSYNC, ()),
                 ("open-sync", os.O_SYNC, 0, os.O_SYNC, ()),
                 ("call-dsync", 0, os.RWF_DSYNC, os.O_DSYNC, ()),
                 ("call-sync", 0, os.RWF_SYNC, os.O_SYNC, ()))
        for index, (case, open_flags, call_flags, expected, sync_modes) in enumerate(cases):
            seen = len([row for row in rows() if row[0] == "W"])
            fd = os.open(path, os.O_RDWR | open_flags)
            twin = os.dup(fd)
            try:
                value = bytes([0x61 + index]) * GRAIN
                with mmap.mmap(-1, GRAIN) as body:
                    body[:] = value
                    assert os.pwritev(twin, [body], 0, call_flags) == GRAIN
                assert os.pread(twin, GRAIN, 0) == value
                writes = [row for row in rows() if row[0] == "W"]
                assert len(writes) == seen + 1, (case, writes)
                _, fh, flags, wf = writes[-1]
                assert flags & os.O_SYNC == expected and not wf & 1, (case, writes[-1])
                assert not [row for row in rows() if row[0] == "S" and row[1] == fh], (case, fh)
                for data_only in sync_modes:
                    (os.fdatasync if data_only else os.fsync)(twin)
                os.close(fd)
                fd = None
                assert os.pread(twin, GRAIN, 0) == value
            finally:
                if fd is not None:
                    os.close(fd)
                os.close(twin)
            until(lambda: any(op == "R" and handle == fh for op, handle, _, _ in rows()),
                  f"release of {case} handle")
            operations = [(op, flags) for op, handle, flags, _ in rows() if handle == fh]
            assert operations == [("W", flags), *(("S", mode) for mode in sync_modes),
                                  ("F", 0), ("F", 0), ("R", 0)], (case, operations)
            print(f"PASS: {case}, sync bits {flags & os.O_SYNC:#x}, "
                  f"FUSE WRITE followed by {sync_modes} sync modes, two FLUSHes and one RELEASE", flush=True)
        unmount(target, owner)
        owner = mount(*spec)
        assert pread(path, 0, GRAIN) == value
        assert pread(target / "beta", 0, GRAIN) == b"B" * GRAIN
        assert pread(member, DATA, GRAIN) == b"A" * GRAIN
        unmount(target, owner)
        print("PASS: exact live, disjoint and retained bytes after reopen", flush=True)

    def check_wide_wire():
        shim = wire_shim()
        for wide in (False, True):
            size = (2 if wide else 1) * GRAIN
            tag = "wide" if wide else "narrow"
            member, target, events = (scratch / f"{tag}-{part}" for part in ("member", "mount", "events"))
            target.mkdir()
            ids = (("b1" if wide else "a1") * 16, "a2" * 16, "a3" * 16)
            spec = member, target, f"arena-qa-wire-{tag}", *ids
            subprocess.run([binaries / "tidefs-arena-seed", member, *spec[2:], "8", "--wide-alpha"],
                           input=KEY, check=True, timeout=6)
            env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
            env.update(LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_WRITE_FLAGS=str(events))
            if wide:
                env["TIDEFS_ARENA_QA_PROBE_WIDE_WRITE"] = "1"
            owner = mount(*spec, env=env)
            init, = [line.split()[1:] for line in events.read_text().splitlines() if line.startswith("INIT ")]
            minor, max_pages_cap, max_write, max_pages = map(int, init)
            assert minor >= 28 and max_pages_cap and max_write == size
            assert max_pages == size // os.sysconf("SC_PAGESIZE")
            print(f"{tag}: FUSE INIT minor {minor}, max_write {max_write}, max_pages {max_pages}", flush=True)
            path = target / "alpha"
            assert path.stat().st_size == 2 * GRAIN

            def check_files(alpha):
                assert pread(path, 0, GRAIN) == alpha[:GRAIN]
                assert pread(path, GRAIN, GRAIN) == alpha[GRAIN:]
                assert pread(target / "beta", 0, GRAIN) == b"B" * GRAIN
                assert [pread(member, DATA + n * GRAIN, GRAIN) for n in range(3)] == [x * GRAIN for x in (b"A", b"B", b"C")]

            original = b"A" * GRAIN + b"C" * GRAIN
            check_files(original)
            for i, method in enumerate(("pwrite", "pwritev")):
                before = len(events.read_text().splitlines())
                selectors = [pread(member, off, FRAME) for off in COPIES]
                new = bytes([0x61 + i]) * GRAIN + bytes([0x71 + i]) * GRAIN
                fd = os.open(path, os.O_RDWR | os.O_DIRECT)
                try:
                    with mmap.mmap(-1, 2 * GRAIN) as body:
                        body[:] = new
                        def submit():
                            if method == "pwrite":
                                return os.pwrite(fd, body, 0)
                            with memoryview(body) as view:
                                return os.pwritev(fd, [view[:GRAIN], view[GRAIN:]], 0)
                        if wide:
                            expect_io({errno.EOPNOTSUPP}, submit)
                        else:
                            assert submit() == 2 * GRAIN
                            os.fsync(fd)
                finally:
                    os.close(fd)
                rows = [line.split() for line in events.read_text().splitlines()[before:]]
                writes = [(int(off), int(length)) for op, _, _, _, off, length in rows if op == "W"]
                assert writes == ([(0, 2 * GRAIN)] if wide else [(0, GRAIN), (GRAIN, GRAIN)]), rows
                assert all(not int(row[3]) & 1 for row in rows if row[0] == "W")
                print(f"PASS: {tag} {method}, FUSE writes {writes}", flush=True)
                if wide:
                    assert [pread(member, off, FRAME) for off in COPIES] == selectors
                check_files(original if wide else new)
            unmount(target, owner)
            owner = mount(*spec)
            check_files(original if wide else new)
            unmount(target, owner)
            print(f"PASS: {tag} exact live, disjoint and retained bytes after reimport", flush=True)

    def check_live_write(shim):
        for index, outcome in enumerate(("cut", "sync", "error", "open-sync", "call-sync")):
            member, target = scratch / f"live-{outcome}", scratch / f"mount-{outcome}"
            target.mkdir()
            name = f"arena-qa-live-{outcome}"
            spec = member, target, name, f"{0x71 + index:02x}" * 16, "7a" * 16, "7b" * 16
            subprocess.run([binaries / "tidefs-arena-seed", member, *spec[2:], "5"],
                           input=KEY, check=True, timeout=6)
            arm, ready, release, fail = (scratch / f"{outcome}-{v}" for v in ("arm", "ready", "release", "fail"))
            env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_LIVE_WRITE="1",
                       TIDEFS_ARENA_QA_STAGE="before-witness", TIDEFS_ARENA_QA_MEMBER=str(member),
                       TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                       TIDEFS_ARENA_QA_RELEASE=str(release), TIDEFS_ARENA_QA_FAIL=str(fail))
            owner = mount(*spec, env=env)
            path, peer = target / "alpha", target / "beta"
            prior = [pread(member, at, FRAME) for at in COPIES]
            prior_mtime = path.stat().st_mtime_ns
            fd = os.open(path, os.O_RDWR | (os.O_SYNC if outcome == "open-sync" else 0))
            twin = os.dup(fd)
            reader = os.open(path, os.O_RDONLY)
            value = bytes([0x61 + index]) * GRAIN

            def write():
                with mmap.mmap(-1, GRAIN) as body:
                    body[:] = value
                    flags = os.RWF_DSYNC if outcome == "call-sync" else 0
                    assert os.pwritev(fd, [body], 0, flags) == GRAIN

            try:
                arm.touch()
                with concurrent.futures.ThreadPoolExecutor(max_workers=4) as threads:
                    request = threads.submit(write)
                    try:
                        until(ready.exists, f"{outcome} at pre-witness gate")
                        assert [pread(member, at, FRAME) for at in COPIES] == prior
                        print(f"live-write {outcome}: publisher parked before witness", flush=True)
                        def probe(call, *args):
                            return threads.submit(call, *args).result(timeout=3)
                        if outcome in ("open-sync", "call-sync"):
                            assert not request.done(), f"{outcome} WRITE replied before publication"
                            expect_io({errno.EAGAIN}, lambda: probe(os.pread, reader, GRAIN, 0))
                        else:
                            request.result(timeout=3)
                            print(f"live-write {outcome}: ordinary write returned", flush=True)
                            assert probe(os.pread, reader, GRAIN, 0) == value
                            assert probe(path.stat).st_mtime_ns > prior_mtime
                        assert probe(pread, peer, 0, GRAIN) == b"B" * GRAIN
                        if outcome == "cut":
                            kill_owner(target, owner)
                        elif outcome in ("sync", "error"):
                            sync = threads.submit(os.fsync, fd)
                            close = threads.submit(os.close, twin)
                            twin = None
                            time.sleep(0.08)
                            assert not sync.done() and not close.done(), "barrier replied before publication"
                            if outcome == "error":
                                fail.touch()
                            arm.unlink()
                            release.touch()
                            if outcome == "error":
                                expect_io({errno.EIO}, lambda: sync.result(timeout=3))
                                expect_io({errno.EIO}, lambda: close.result(timeout=3))
                                expect_io({errno.EIO}, lambda: pread(path, 0, GRAIN))
                            else:
                                sync.result(timeout=3)
                                close.result(timeout=3)
                                selected_mtime = path.stat().st_mtime_ns
                                assert selected_mtime > prior_mtime
                        else:
                            arm.unlink()
                            release.touch()
                            request.result(timeout=3)
                    finally:
                        release.touch()
                if outcome in ("error", "cut"):
                    expect_io({errno.EIO, errno.ENOTCONN}, lambda: os.close(fd))
                else:
                    os.close(fd)
                fd = None
            finally:
                try:
                    os.close(reader)
                except OSError:
                    if outcome not in ("error", "cut"):
                        raise
                if fd is not None:
                    try:
                        os.close(fd)
                    except OSError:
                        pass
                if twin is not None:
                    try:
                        os.close(twin)
                    except OSError:
                        if outcome not in ("error", "cut"):
                            raise
            if outcome in ("sync", "error"):
                kill_owner(target, owner)
            elif outcome != "cut":
                unmount(target, owner)
            owner = mount(*spec)
            expected = b"A" * GRAIN if outcome in ("cut", "error") else value
            assert pread(path, 0, GRAIN) == expected and pread(peer, 0, GRAIN) == b"B" * GRAIN
            assert pread(member, DATA, GRAIN) == b"A" * GRAIN
            assert pread(member, DATA + GRAIN, GRAIN) == b"B" * GRAIN
            if outcome == "sync":
                assert path.stat().st_mtime_ns == selected_mtime
            unmount(target, owner)
            print(f"PASS: live-write {outcome}, ordered reply and exact cold bytes", flush=True)

    def check_full_rows(shim):
        from compare import arena_use

        # Only the preceding release of the QA mount fills to 128 rows.
        # Do not let the candidate manufacture the state it must recover.
        assert row_baseline.is_file()
        for index, (stage, outcome) in enumerate((("before-witness", "resume"),
                                                  ("before-witness", "error"),
                                                  ("witness", "cut"),
                                                  ("one-normal", "cut"))):
            member, target = scratch / f"rows-{index}", scratch / f"rows-target-{index}"
            target.mkdir()
            spec = member, target, f"arena-qa-rows-{index}", f"{0x91 + index:02x}" * 16, "98" * 16, "99" * 16
            subprocess.run([binaries / "tidefs-arena-seed", member, *spec[2:], "256"], input=KEY, check=True, timeout=6)
            # Keep the stock owner on the same host service sockets.
            args = [member, target, locks, sockets, *spec[2:]]
            env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
            old = spawn(str(row_baseline), args, KEY, f"tidefsd {spec[2]}", env=env)
            mounted.append(target)
            until(lambda: os.path.ismount(target) or old.poll() is not None, "baseline full-row mount")
            assert old.poll() is None
            alpha, beta = target / "alpha", target / "beta"
            for i in range(1, 129):
                overwrite(alpha, i)
            expect_io({errno.EAGAIN}, lambda: overwrite(alpha, 0xD0))
            unmount(target, old)
            usage = arena_use(member, 256)
            assert usage["retired_bytes"] == 128 * GRAIN and usage["free_bytes"] == 126 * GRAIN
            assert pread(member, DATA + 2 * GRAIN, GRAIN) == b"\x01" * GRAIN

            peer, peer_target = scratch / f"peer-{index}", scratch / f"peer-target-{index}"
            peer_target.mkdir()
            peer_spec = peer, peer_target, f"arena-qa-row-peer-{index}", f"{0xA1 + index:02x}" * 16, "a8" * 16, "a9" * 16
            subprocess.run([binaries / "tidefs-arena-seed", peer, *peer_spec[2:], "5"], input=KEY, check=True, timeout=6)
            other = mount(*peer_spec, env=env)
            arm, ready, release, fail = (scratch / f"row-{index}-{file}" for file in ("arm", "ready", "release", "fail"))
            env.update(LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE=stage, TIDEFS_ARENA_QA_MEMBER=str(member),
                       TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                       TIDEFS_ARENA_QA_RELEASE=str(release), TIDEFS_ARENA_QA_FAIL=str(fail))
            owner = mount(*spec, env=env)
            prior = pread(member, COPIES[0], FRAME)
            arm.touch()
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as threads:
                request = threads.submit(overwrite, alpha, 0xD1)
                try:
                    def at_gate():
                        assert not request.done(), request.exception() if request.done() else None
                        return ready.exists()
                    until(at_gate, f"row-only drain {stage}")
                    copies = [pread(member, at, FRAME) for at in COPIES]
                    if stage == "before-witness":
                        assert copies == [prior] * 3
                    elif stage == "witness":
                        assert copies[:2] == [prior] * 2 and word(copies[2], 40) == word(prior, 40) + 1
                    else:
                        assert copies[:2].count(prior) == 1 and word(copies[2], 40) == word(prior, 40) + 1
                    assert pread(member, DATA + 2 * GRAIN, GRAIN) == b"\x01" * GRAIN
                    assert threads.submit(pread, beta, 0, GRAIN).result(timeout=3) == b"B" * GRAIN
                    assert threads.submit(pread, peer_target / "beta", 0, GRAIN).result(timeout=3) == b"B" * GRAIN
                    threads.submit(overwrite, peer_target / "alpha", 0xD2).result(timeout=3)
                    assert not request.done(), "row release acknowledged before selection"
                    if outcome == "cut":
                        kill_owner(target, owner)
                    elif outcome == "error":
                        fail.touch()
                finally:
                    arm.unlink(missing_ok=True)
                    release.touch()
                if outcome == "resume":
                    request.result(timeout=6)
                    unmount(target, owner)
                elif outcome == "error":
                    expect_io({errno.EIO}, lambda: request.result(timeout=6))
                    expect_io({errno.EIO}, lambda: pread(beta, 0, GRAIN))
                    kill_owner(target, owner)
                else:
                    expect_io({errno.ENOTCONN, errno.EIO}, lambda: request.result(timeout=6))
            owner = mount(*spec)
            exact = b"\xd1" if outcome == "resume" else b"\x80"
            assert pread(alpha, 0, GRAIN) == exact * GRAIN
            assert pread(beta, 0, GRAIN) == b"B" * GRAIN
            assert pread(peer_target / "alpha", 0, GRAIN) == b"\xd2" * GRAIN
            assert pread(member, DATA, GRAIN) == b"A" * GRAIN
            assert pread(member, DATA + GRAIN, GRAIN) == b"B" * GRAIN
            usage = arena_use(member, 256)
            expected_rows = 128 if outcome == "error" or stage == "witness" else 127
            assert usage["retired_bytes"] == expected_rows * GRAIN, usage
            if outcome == "resume":
                assert pread(member, DATA + 2 * GRAIN, GRAIN) == b"\xd1" * GRAIN
            else:
                assert pread(member, DATA + 2 * GRAIN, GRAIN) == b"\x01" * GRAIN
                overwrite(alpha, 0xD3)
                assert pread(alpha, 0, GRAIN) == b"\xd3" * GRAIN
            unmount(target, owner)
            unmount(peer_target, other)
            print(f"PASS: full retirement rows with free grains, {stage} {outcome}, exact recovery", flush=True)

    def check_wide_commit(shim, whole=False):
        stages = ("before-witness", "witness", "one-normal", "second-body", "short-second", "damaged-second")
        for index, stage in enumerate(stages):
            member, target, peer_member, peer_target = (scratch / f"pair-{index}-{name}" for name in ("member", "target", "peer", "peer-target"))
            target.mkdir()
            peer_target.mkdir()
            primary = member, target, f"arena-qa-pair-{index}", f"{0xd0 + index:02x}" * 16, "f1" * 16, "f2" * 16
            peer = peer_member, peer_target, f"arena-qa-pair-peer-{index}", f"{0xe0 + index:02x}" * 16, "f3" * 16, "f4" * 16
            for spec, mode in ((primary, ["--wide-alpha"]), (peer, [])):
                subprocess.run([binaries / "tidefs-arena-seed", spec[0], *spec[2:], "8", *mode], input=KEY, check=True, timeout=6)
            env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
            arm, ready, release = (scratch / f"pair-{index}-{name}" for name in ("arm", "ready", "release"))
            cut = dict(env, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE="before-witness" if stage == "damaged-second" else stage,
                       TIDEFS_ARENA_QA_MEMBER=str(member), TIDEFS_ARENA_QA_ARM=str(arm),
                       TIDEFS_ARENA_QA_READY=str(ready), TIDEFS_ARENA_QA_RELEASE=str(release))
            host_cut = stage in ("second-body", "short-second")
            worker = spawn("tidefs-arena-host", ["write", sockets, locks, 3, 2], env=cut if host_cut else env)
            until((sockets / "arena-write.sock").is_socket, "pair WRITE service")
            owner = mount(*primary, env=dict(env if host_cut else cut, TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE="1",
                                              TIDEFS_ARENA_QA_WHOLE_HOST_POST="1" if whole else "0"))
            other = mount(*peer, env=env)
            prior = pread(member, COPIES[0], FRAME)
            path = target / "alpha"
            def write_pair():
                fd = os.open(path, os.O_RDWR | os.O_DIRECT)
                try:
                    with mmap.mmap(-1, GRAIN * 2) as data:
                        data[:] = b"\xc1" * GRAIN + b"\xc2" * GRAIN
                        assert os.pwrite(fd, data, 0) == 2 * GRAIN
                    os.fsync(fd)
                finally:
                    os.close(fd)
            reader = os.open(path, os.O_RDONLY)
            arm.touch()
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as threads:
                request = threads.submit(write_pair)
                try:
                    if stage == "short-second":
                        expect_io({errno.EIO}, lambda: request.result(timeout=6))
                        assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
                        assert pread(member, DATA + 4 * GRAIN, GRAIN) == b"\xc2" * (GRAIN // 2) + bytes(GRAIN // 2)
                    else:
                        def at_gate():
                            assert not request.done(), request.exception() if request.done() else None
                            return ready.exists()
                        until(at_gate, f"two-grain {stage} gate")
                        copies = [pread(member, at, FRAME) for at in COPIES]
                        assert not request.done()
                        if stage in ("before-witness", "damaged-second", "second-body"):
                            assert copies == [prior] * 3
                        elif stage == "witness":
                            assert copies[:2] == [prior] * 2 and word(copies[2], 40) == word(prior, 40) + 1
                        else:
                            assert copies[:2].count(prior) == 1 and word(copies[2], 40) == word(prior, 40) + 1
                        if stage == "second-body":
                            until(lambda: pread(member, DATA + 3 * GRAIN, GRAIN) == b"\xc1" * GRAIN, "first host placement")
                        for target_path in (target / "beta", peer_target / "beta"):
                            assert threads.submit(pread, target_path, 0, GRAIN).result(timeout=3) == b"B" * GRAIN
                        threads.submit(overwrite, peer_target / "alpha", 0xD6).result(timeout=3)
                        expect_io({errno.EAGAIN}, lambda: os.pread(reader, GRAIN, 0))
                        if stage in ("witness", "one-normal"):
                            kill_owner(target, owner)
                        if stage == "damaged-second":
                            assert pread(member, DATA + 4 * GRAIN, GRAIN) == b"\xc2" * GRAIN
                            replace_byte(member, DATA + 4 * GRAIN, b"!")
                finally:
                    arm.unlink(missing_ok=True)
                    release.touch()
                if stage in ("before-witness", "second-body"):
                    request.result(timeout=6)
                    assert word(pread(member, COPIES[0], FRAME), 40) == word(prior, 40) + 1
                elif stage in ("witness", "one-normal"):
                    expect_io({errno.EIO, errno.ENOTCONN}, lambda: request.result(timeout=6))
                elif stage == "damaged-second":
                    expect_io({errno.EIO}, lambda: request.result(timeout=6))
                    kill_owner(target, owner)
                else:
                    # No half became visible and the two credits can be used again.
                    assert pread(path, 0, GRAIN) == b"A" * GRAIN and pread(path, GRAIN, GRAIN) == b"C" * GRAIN
                    write_pair()
                    assert word(pread(member, COPIES[0], FRAME), 40) == word(prior, 40) + 1
            if stage in ("witness", "one-normal", "damaged-second"):
                expect_io({errno.EIO, errno.ENOTCONN}, lambda: os.close(reader))
            else:
                os.close(reader)
                unmount(target, owner)
            owner = mount(*primary, env=env)
            new = stage in ("before-witness", "one-normal", "second-body", "short-second")
            assert pread(path, 0, GRAIN) == (b"\xc1" if new else b"A") * GRAIN
            assert pread(path, GRAIN, GRAIN) == (b"\xc2" if new else b"C") * GRAIN
            assert pread(target / "beta", 0, GRAIN) == b"B" * GRAIN
            assert [pread(member, DATA + n * GRAIN, GRAIN) for n in range(3)] == [x * GRAIN for x in (b"A", b"B", b"C")]
            unmount(target, owner)
            unmount(peer_target, other)
            worker.terminate()
            worker.wait(timeout=6)
            (sockets / "arena-write.sock").unlink(missing_ok=True)
            print(f"PASS: two-grain {stage}, exact visible and retained bytes after reimport", flush=True)

    def check_mixed_admission(shim, expect_parked):
        wire = wire_shim()
        for first in ("wide", "narrow"):
            member, target, peer_member, peer_target = (scratch / f"mixed-{first}-{part}"
                                                        for part in ("member", "target", "peer", "peer-target"))
            target.mkdir()
            peer_target.mkdir()
            primary = member, target, f"arena-qa-mixed-{first}", ("d1" if first == "wide" else "d2") * 16, "f1" * 16, "f2" * 16
            peer = peer_member, peer_target, f"arena-qa-mixed-peer-{first}", ("d3" if first == "wide" else "d4") * 16, "f3" * 16, "f4" * 16
            for spec, mode in ((primary, ["--wide-alpha"]), (peer, [])):
                subprocess.run([binaries / "tidefs-arena-seed", spec[0], *spec[2:], "8", *mode], input=KEY, check=True, timeout=6)
            env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
            arm, ready, release, events = (scratch / f"mixed-{first}-{part}" for part in ("arm", "ready", "release", "wire"))
            cut = dict(env, LD_PRELOAD=f"{shim}:{wire}", TIDEFS_ARENA_QA_WRITE_FLAGS=str(events),
                       TIDEFS_ARENA_QA_STAGE="before-witness", TIDEFS_ARENA_QA_MEMBER=str(member),
                       TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                       TIDEFS_ARENA_QA_RELEASE=str(release), TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE="1",
                       TIDEFS_ARENA_QA_MIXED_ADMISSION="1")
            owner = mount(*primary, env=cut)
            other = mount(*peer, env=env)
            alpha, beta = target / "alpha", target / "beta"
            prior = pread(member, COPIES[0], FRAME)
            bodies = {"wide": (alpha, b"\xc1" * GRAIN + b"\xc2" * GRAIN), "narrow": (beta, b"\xc3" * GRAIN)}
            second = "narrow" if first == "wide" else "wide"

            def submit(fd, length, body):
                with mmap.mmap(-1, length) as aligned:
                    aligned[:] = body
                    return os.pwrite(fd, aligned, 0)

            fds = {name: os.open(path, os.O_RDWR | os.O_DIRECT) for name, (path, _) in bodies.items()}
            try:
                arm.touch()
                with concurrent.futures.ThreadPoolExecutor(max_workers=3) as threads:
                    first_write = threads.submit(submit, fds[first], len(bodies[first][1]), bodies[first][1])
                    try:
                        until(ready.exists, "first publication at held witness")
                        assert not first_write.done()
                        second_write = threads.submit(submit, fds[second], len(bodies[second][1]), bodies[second][1])
                        until(lambda: events.read_text().count("\nW ") >= 2, "second FUSE WRITE at same owner")
                        observed = [int(line.split()[-1]) for line in events.read_text().splitlines() if line.startswith("W ")]
                        assert observed == [len(bodies[first][1]), len(bodies[second][1])], observed
                        # Drive the existing host lanes from a different Pool.
                        assert threads.submit(pread, peer_target / "beta", 0, GRAIN).result(timeout=3) == b"B" * GRAIN
                        threads.submit(overwrite, peer_target / "alpha", 0xD6).result(timeout=3)
                        assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
                        # Only the first request has a body on the member.
                        placed_grains = len(bodies[first][1]) // GRAIN
                        assert pread(member, DATA + 3 * GRAIN, len(bodies[first][1])) == bodies[first][1]
                        assert pread(member, DATA + (3 + placed_grains) * GRAIN, GRAIN) == bytes(GRAIN)
                        assert not first_write.done()
                        if expect_parked:
                            assert not second_write.done(), second_write.exception()
                            # This inode-specific read can only be refused
                            # after the dispatcher retained the second WRITE.
                            expect_io({errno.EAGAIN}, lambda: threads.submit(os.pread, fds[second], GRAIN, 0).result(timeout=3))
                        else:
                            expect_io({errno.EAGAIN}, lambda: second_write.result(timeout=3))
                    finally:
                        arm.unlink(missing_ok=True)
                        release.touch()
                    assert first_write.result(timeout=6) == len(bodies[first][1])
                    if expect_parked:
                        assert second_write.result(timeout=6) == len(bodies[second][1])
                    for fd in fds.values():
                        os.fsync(fd)
            finally:
                for fd in fds.values():
                    os.close(fd)
            selected = pread(member, COPIES[0], FRAME)
            assert word(selected, 40) == word(prior, 40) + (2 if expect_parked else 1)
            unmount(target, owner)
            owner = mount(*primary, env=env)
            expected_a = bodies["wide"][1] if expect_parked or first == "wide" else b"A" * GRAIN + b"C" * GRAIN
            expected_b = bodies["narrow"][1] if expect_parked or first == "narrow" else b"B" * GRAIN
            assert pread(alpha, 0, GRAIN) + pread(alpha, GRAIN, GRAIN) == expected_a
            assert pread(beta, 0, GRAIN) == expected_b
            assert [pread(member, DATA + n * GRAIN, GRAIN) for n in range(3)] == [x * GRAIN for x in (b"A", b"B", b"C")]
            assert pread(peer_target / "alpha", 0, GRAIN) == b"\xd6" * GRAIN
            unmount(target, owner)
            unmount(peer_target, other)
            print(f"PASS: {first} first, second WRITE {'parked then durable' if expect_parked else 'EAGAIN'}, peer progress and exact recovery", flush=True)

    def check_split_post():
        shim = scratch / "split-post.so"
        subprocess.run(["cc", "-std=gnu11", "-Werror", "-Wall", "-Wextra", "-shared", "-fPIC", "-o", shim,
                        pathlib.Path(__file__).with_name("split-post.c"), "-ldl"], check=True, timeout=6)
        env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
        for index, mode in enumerate(("pool-busy", "host-busy", "unsent", "uncertain")):
            root = scratch / mode
            root.mkdir()
            primary = root / "member", root / "mount", f"arena-qa-post-{mode}", f"{0xd0 + index:02x}" * 16, "f1" * 16, "f2" * 16
            peers = [(root / f"peer-{letter}", root / f"mount-{letter}", f"arena-qa-peer-{letter}-{mode}",
                      f"{0xe0 + n:02x}" * 16, "f3" * 16, "f4" * 16) for n, letter in enumerate(("a", "b"))]
            for i, spec in enumerate((primary, *peers)):
                spec[1].mkdir()
                subprocess.run([binaries / "tidefs-arena-seed", spec[0], *spec[2:], "8", *([] if i else ["--wide-alpha"])],
                               input=KEY, check=True, timeout=6)
            instrumented = dict(env, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_SPLIT_ROOT=str(root))
            if mode == "pool-busy":
                workers, cap = 2, 1
            else:
                workers, cap = 3, 2
            worker = spawn("tidefs-arena-host", ["write", sockets, locks, workers, cap],
                           env=dict(instrumented, TIDEFS_ARENA_QA_SPLIT_MODE="host"))
            until((sockets / "arena-write.sock").is_socket, "split WRITE endpoint")
            owner = mount(*primary, env=dict(instrumented, TIDEFS_ARENA_QA_SPLIT_MODE=mode,
                                              TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE="1"))
            other = [mount(*peer, env=env) for peer in peers]
            member, target, _, pool, *_ = primary
            alpha = target / "alpha"
            prior = pread(member, COPIES[0], FRAME)
            raw = b"\xc1" * GRAIN + b"\xc2" * GRAIN

            def write_pair(fd):
                with mmap.mmap(-1, len(raw)) as aligned:
                    aligned[:] = raw
                    return os.pwrite(fd, aligned, 0)

            fd = os.open(alpha, os.O_RDWR | os.O_DIRECT)
            disjoint = os.open(target / "beta", os.O_RDONLY)
            (root / "arm").touch()
            with concurrent.futures.ThreadPoolExecutor(max_workers=4) as threads:
                peer_jobs = []
                try:
                    if mode == "host-busy":
                        for n, peer in enumerate(peers):
                            peer_jobs.append(threads.submit(overwrite, peer[1] / "alpha", 0xD1 + n))
                            until((root / ("peer-a.enter" if n == 0 else "peer-b.enter")).exists,
                                  "another Pool holds a worker")
                    request = threads.submit(write_pair, fd)
                    until((root / "first.enter").exists, "first accepted host placement")
                    marker = {"pool-busy": "second.busy", "host-busy": "second.busy",
                              "unsent": "second.unsent", "uncertain": "second.eof"}[mode]
                    until((root / marker).exists, f"classified {mode} outcome")
                    assert (root / "second.enter").exists() == (mode == "uncertain")
                    if mode == "uncertain":
                        assert (root / "second.no-result").exists()
                        expect_io({errno.EIO}, lambda: request.result(timeout=3))
                        expect_io({errno.EIO}, lambda: os.pread(disjoint, GRAIN, 0))
                        assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
                        kill_owner(target, owner)
                        refuse_mount(primary, b"delegated member I/O")
                        # One drained worker is not enough; the second holds
                        # this exact predecessor's import lock independently.
                        (root / "first.release").touch()
                        until(lambda: pread(member, DATA + 3 * GRAIN, GRAIN) == raw[:GRAIN], "first body safely drained")
                        refuse_mount(primary, b"delegated member I/O")
                    else:
                        assert not request.done(), request.exception() if request.done() else None
                        assert os.pread(disjoint, GRAIN, 0) == b"B" * GRAIN
                        assert pread(peers[0][1] / "beta", 0, GRAIN) == b"B" * GRAIN
                        if mode == "pool-busy":
                            # The Pool's own cap refused the pair, but did
                            # not consume the other Pool's host worker.
                            threads.submit(overwrite, peers[0][1] / "alpha", 0xD6).result(timeout=3)
                        assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
                finally:
                    (root / "arm").unlink(missing_ok=True)
                    for gate in ("first", "second", "peer-a", "peer-b"):
                        (root / f"{gate}.release").touch()
                for job in peer_jobs:
                    job.result(timeout=6)
                if mode != "uncertain":
                    expected_errno = errno.EPIPE if mode == "unsent" else errno.EAGAIN
                    expect_io({expected_errno}, lambda: request.result(timeout=6))
            if mode == "uncertain":
                # A dead FUSE connection may report ENOTCONN during close.
                for handle in (disjoint, fd):
                    try:
                        os.close(handle)
                    except OSError as error:
                        assert error.errno in (errno.ENOTCONN, errno.EIO), error
                with (locks / pool).open("rb") as record:
                    def drained():
                        try:
                            fcntl.flock(record, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        except BlockingIOError:
                            return False
                        fcntl.flock(record, fcntl.LOCK_UN)
                        return True
                    until(drained, "both accepted workers released old custody")
                assert pread(member, DATA + 3 * GRAIN, 2 * GRAIN) == raw
                assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
                owner = mount(*primary, env=dict(env, TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE="1"))
                assert [allocation_state(member, pread(member, COPIES[0], FRAME), grain) for grain in (3, 4)] == [0, 0]
            else:
                os.close(disjoint)
                os.close(fd)
                assert pread(member, DATA + 3 * GRAIN, GRAIN) == raw[:GRAIN]
                assert pread(member, DATA + 4 * GRAIN, GRAIN) == bytes(GRAIN)
                assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
                assert [allocation_state(member, prior, grain) for grain in (3, 4)] == [0, 0]
            assert pread(alpha, 0, GRAIN) + pread(alpha, GRAIN, GRAIN) == b"A" * GRAIN + b"C" * GRAIN
            assert pread(target / "beta", 0, GRAIN) == b"B" * GRAIN
            if mode == "pool-busy":
                # A single-grain request succeeds after the pair releases.
                overwrite(target / "beta", 0xE7)
                expected_alpha, expected_beta = b"A" * GRAIN + b"C" * GRAIN, b"\xe7" * GRAIN
            else:
                current = pread(member, COPIES[0], FRAME)
                fd = os.open(alpha, os.O_RDWR | os.O_DIRECT)
                try:
                    assert write_pair(fd) == len(raw)
                    os.fsync(fd)
                finally:
                    os.close(fd)
                assert word(pread(member, COPIES[0], FRAME), 40) == word(current, 40) + 1
                expected_alpha, expected_beta = raw, b"B" * GRAIN
            unmount(target, owner)
            owner = mount(*primary, env=env)
            assert pread(alpha, 0, GRAIN) + pread(alpha, GRAIN, GRAIN) == expected_alpha
            assert pread(target / "beta", 0, GRAIN) == expected_beta
            assert [pread(member, DATA + n * GRAIN, GRAIN) for n in range(3)] == [x * GRAIN for x in (b"A", b"B", b"C")]
            unmount(target, owner)
            for peer, process in zip(peers, other):
                unmount(peer[1], process)
            worker.terminate()
            worker.wait(timeout=6)
            (sockets / "arena-write.sock").unlink(missing_ok=True)
            print(f"PASS: split host post {mode}, exact custody and reimport", flush=True)

    def check_whole_post():
        shim = scratch / "whole-post.so"
        subprocess.run(["cc", "-std=gnu11", "-Werror", "-Wall", "-Wextra", "-shared", "-fPIC", "-o", shim,
                        pathlib.Path(__file__).with_name("split-post.c"), "-ldl"], check=True, timeout=6)
        env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
        for case, occupied in (("one-worker", 1), ("no-worker", 2), ("owner-death", 1)):
            crash = case == "owner-death"
            root = scratch / case
            root.mkdir()
            primary = root / "member", root / "mount", f"arena-qa-whole-{occupied}", f"d{occupied}" * 16, "f1" * 16, "f2" * 16
            peers = [(root / f"peer-{letter}", root / f"mount-{letter}", f"arena-qa-whole-peer-{letter}-{occupied}",
                      f"{0xe0 + n:02x}" * 16, "f3" * 16, "f4" * 16) for n, letter in enumerate(("a", "b"))]
            for i, spec in enumerate((primary, *peers)):
                spec[1].mkdir()
                subprocess.run([binaries / "tidefs-arena-seed", spec[0], *spec[2:], "8", *([] if i else ["--wide-alpha"])],
                               input=KEY, check=True, timeout=6)
            instrumented = dict(env, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_SPLIT_ROOT=str(root), TIDEFS_ARENA_QA_SPLIT_MODE="host")
            worker = spawn("tidefs-arena-host", ["write", sockets, locks, 2, 1], env=instrumented)
            until((sockets / "arena-write.sock").is_socket, "whole WRITE endpoint")
            owner = mount(*primary, env=dict(env, TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE="1", TIDEFS_ARENA_QA_WHOLE_HOST_POST="1"))
            others = [mount(*peer, env=env) for peer in peers]
            member, target, _, pool, *_ = primary
            alpha = target / "alpha"
            prior = pread(member, COPIES[0], FRAME)
            payload = b"\xc1" * GRAIN + b"\xc2" * GRAIN
            fd = os.open(alpha, os.O_RDWR | os.O_DIRECT)

            def write_pair():
                with mmap.mmap(-1, len(payload)) as aligned:
                    aligned[:] = payload
                    return os.pwrite(fd, aligned, 0)

            try:
                (root / "arm").touch()
                with concurrent.futures.ThreadPoolExecutor(max_workers=4) as threads:
                    jobs = []
                    try:
                        for n in range(occupied):
                            jobs.append(threads.submit(overwrite, peers[n][1] / "alpha", 0xD1 + n))
                            until((root / ("peer-a.enter" if n == 0 else "peer-b.enter")).exists, "held peer worker")
                        pair = threads.submit(write_pair)
                        if occupied == 1:
                            until((root / "first.enter").exists, "pair admitted with one free worker")
                            assert not (root / "second.enter").exists()
                            assert not pair.done()
                        else:
                            expect_io({errno.EAGAIN}, lambda: pair.result(timeout=3))
                            assert not (root / "first.enter").exists() and not (root / "second.enter").exists()
                        assert pread(member, DATA + 3 * GRAIN, 2 * GRAIN) == bytes(2 * GRAIN)
                        assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
                        assert pread(target / "beta", 0, GRAIN) == b"B" * GRAIN
                        assert pread(peers[0][1] / "beta", 0, GRAIN) == b"B" * GRAIN
                        if occupied == 1:
                            (root / "first.release").touch()
                            until((root / "second.enter").exists, "same host job reaches its second grain")
                            assert pread(member, DATA + 3 * GRAIN, GRAIN) == payload[:GRAIN]
                            assert pread(member, DATA + 4 * GRAIN, GRAIN) == bytes(GRAIN)
                            assert not pair.done() and not jobs[0].done()
                            if crash:
                                kill_owner(target, owner)
                                expect_io({errno.EIO, errno.ENOTCONN, errno.ECONNABORTED}, lambda: pair.result(timeout=6))
                                refuse_mount(primary, b"delegated member I/O")
                            else:
                                (root / "second.release").touch()
                                assert pair.result(timeout=6) == len(payload)
                                assert not jobs[0].done()
                                assert word(pread(member, COPIES[0], FRAME), 40) == word(prior, 40) + 1
                    finally:
                        (root / "arm").unlink(missing_ok=True)
                        for gate in ("first", "second", "peer-a", "peer-b"):
                            (root / f"{gate}.release").touch()
                    for job in jobs:
                        job.result(timeout=6)
                if occupied == 2:
                    assert pread(alpha, 0, GRAIN) + pread(alpha, GRAIN, GRAIN) == b"A" * GRAIN + b"C" * GRAIN
                    assert write_pair() == len(payload)
                    assert word(pread(member, COPIES[0], FRAME), 40) == word(prior, 40) + 1
                if not crash:
                    os.fsync(fd)
            finally:
                try:
                    os.close(fd)
                except OSError as error:
                    assert crash and error.errno in (errno.ENOTCONN, errno.EIO, errno.ECONNABORTED), error
            if crash:
                with (locks / pool).open("rb") as record:
                    def drained():
                        try:
                            fcntl.flock(record, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        except BlockingIOError:
                            return False
                        fcntl.flock(record, fcntl.LOCK_UN)
                        return True
                    until(drained, "whole job custody drained after owner death")
                assert pread(member, DATA + 3 * GRAIN, 2 * GRAIN) == payload
                assert [pread(member, at, FRAME) for at in COPIES] == [prior] * 3
            else:
                unmount(target, owner)
            owner = mount(*primary, env=env)
            expected = b"A" * GRAIN + b"C" * GRAIN if crash else payload
            assert pread(alpha, 0, GRAIN) + pread(alpha, GRAIN, GRAIN) == expected
            assert pread(target / "beta", 0, GRAIN) == b"B" * GRAIN
            assert [pread(member, DATA + n * GRAIN, GRAIN) for n in range(3)] == [x * GRAIN for x in (b"A", b"B", b"C")]
            unmount(target, owner)
            for peer, process in zip(peers, others):
                unmount(peer[1], process)
            worker.terminate()
            worker.wait(timeout=6)
            (sockets / "arena-write.sock").unlink(missing_ok=True)
            print(f"PASS: whole host post {case}, exact reimport", flush=True)

    shim = scratch / "cut.so"
    subprocess.run(["cc", "-std=gnu11", "-Werror", "-Wall", "-Wextra", "-shared", "-fPIC", "-o", shim,
                    pathlib.Path(__file__).with_name("cut.c"), "-ldl"], check=True, timeout=6)

    try:
        spawn("tidefs-arena-host", ["read", sockets, locks, 2, 1])
        if split_post:
            until((sockets / "arena-read.sock").is_socket, "READ endpoint")
            check_split_post()
            return
        if wide_commit or whole_post:
            until((sockets / "arena-read.sock").is_socket, "READ endpoint")
            if whole_post:
                check_whole_post()
            check_wide_commit(shim, whole_post)
            return
        if mixed_admission is not None:
            spawn("tidefs-arena-host", ["write", sockets, locks, 3, 2])
            for lane in ("read", "write"):
                until((sockets / f"arena-{lane}.sock").is_socket, f"{lane} endpoint")
            check_mixed_admission(shim, mixed_admission == "park")
            return
        write = spawn("tidefs-arena-host", ["write", sockets, locks, 2, 1])
        for lane in ("read", "write"):
            until((sockets / f"arena-{lane}.sock").is_socket, f"{lane} endpoint")
        if write_contract:
            check_write_contract()
            return
        if wide_wire:
            check_wide_wire()
            return
        if live_write:
            check_live_write(shim)
            return
        if row_baseline is not None:
            check_full_rows(shim)
            return
        pools = []
        for i in range(2):
            member, target = scratch / f"member-{i}", scratch / f"mnt-{i}"
            target.mkdir()
            name = f"arena-qa-mounted-{i}"
            pool, dev, dataset = (f"{n + i * 16:02x}" * 16 for n in (1, 2, 3))
            subprocess.run([binaries / "tidefs-arena-seed", member, name, pool, dev, dataset, "4"],
                           input=KEY, check=True, timeout=6)
            args = member, target, name, pool, dev, dataset
            pools.append((args, mount(*args), member.stat().st_size))
            assert sorted(os.listdir(target)) == ["alpha", "beta"]
            assert pread(target / "alpha", 31, 4) == b"AAAA"
            assert pread(target / "beta", GRAIN - 2, 8) == b"BB"
            assert pread(target / "beta", GRAIN, 8) == b""
            try:
                fd = os.open(target / "alpha", os.O_WRONLY)
                try:
                    os.pwrite(fd, b"short", 1)
                finally:
                    os.close(fd)
            except OSError as error:
                assert error.errno == errno.EOPNOTSUPP
            else:
                raise AssertionError("partial write was accepted")
        print("PASS: native lookup, directory, byte clipping, EOF, unsupported write and exact process titles", flush=True)

        # Quiesce WRITE before issuing one syscall. The READ service and
        # kernel receiver remain live; neither read touches alpha's grain.
        first = pools[0][0][1]
        second = pools[1][0][1]
        started = threading.Event()
        idle_sockets = owner_socket_count(pools[0][1])
        os.kill(write.pid, signal.SIGSTOP)
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as threads:
            try:
                held = threads.submit(overwrite, first / "alpha", 0x51, started)
                assert started.wait(timeout=2)
                expect_pending(pools[0][1], idle_sockets, held)
                read = threads.submit(pread, first / "beta", 9, 6)
                assert read.result(timeout=3) == b"BBBBBB"
                read = threads.submit(pread, second / "alpha", 9, 6)
                assert read.result(timeout=3) == b"AAAAAA"
                assert not held.done(), f"WRITE settled before worker resumed: {held.exception()!r}"
            finally:
                os.kill(write.pid, signal.SIGCONT)
            held.result(timeout=6)
        print("PASS: same-mount and second-Pool kernel reads complete while WRITE is stopped", flush=True)

        physical_births = {}
        for i in range(12):
            overwrite(first / "alpha", 0x60 + i)
            assert pread(first / "alpha", 0, GRAIN) == bytes([0x60 + i]) * GRAIN
            _, _, sector, (grain, epoch, sequence) = selected_offsets(pools[0][0][0])
            assert grain in (2, 3) and pread(pools[0][0][0], sector, GRAIN) == bytes([0x60 + i]) * GRAIN
            assert physical_births.get(grain, (0, 0)) < (epoch, sequence)
            physical_births[grain] = (epoch, sequence)
        assert set(physical_births) == {2, 3}
        overwrite(second / "beta", 0x77)
        for index, (args, owner, initial_size) in enumerate(pools):
            member, target = args[:2]
            assert member.stat().st_size == initial_size
            # Seed grains stay pinned by the retained view after overwrites.
            assert pread(member, 65 << 20, GRAIN) == b"A" * GRAIN
            assert pread(member, (65 << 20) + GRAIN, GRAIN) == b"B" * GRAIN
            unmount(target, owner)
            owner = mount(*args)
            name, expected = ("alpha", 0x6B) if index == 0 else ("beta", 0x77)
            assert pread(target / name, 0, GRAIN) == bytes([expected]) * GRAIN
            unmount(target, owner)
        print("PASS: fixed four-grain media sustain twelve overwrites with exact cold bytes and retained seed grains", flush=True)

        spec = pools[0][0]
        member, target, _, pool, *_ = spec
        owner = mount(*spec)
        overwrite(target / "alpha", 0x81)
        kill_owner(target, owner)
        owner = mount(*spec)
        assert pread(target / "alpha", 0, GRAIN) == b"\x81" * GRAIN
        print("PASS: acknowledged WRITE and fsync survive a killed mounted owner", flush=True)

        idle_sockets = owner_socket_count(owner)
        started = threading.Event()
        os.kill(write.pid, signal.SIGSTOP)
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as threads:
            try:
                pending = threads.submit(overwrite, target / "alpha", 0x82, started)
                assert started.wait(timeout=2)
                expect_pending(owner, idle_sockets, pending)
                kill_owner(target, owner)
                # SCM_RIGHTS in the stopped service's pending socket must
                # hold the import lock, even before a worker dequeues it.
                refuse_mount(spec, b"delegated member I/O")
                assert (locks / pool).exists()
            finally:
                os.kill(write.pid, signal.SIGCONT)
            expect_io({errno.ENOTCONN, errno.EIO}, lambda: pending.result(timeout=6))
        # The host now consumes or rejects the stopped owner's packet and
        # closes the reference. Probe the old inode's flock before takeover.
        with (locks / pool).open("rb") as record:
            def terminal():
                try:
                    fcntl.flock(record, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return False
                fcntl.flock(record, fcntl.LOCK_UN)
                return True
            until(terminal, "queued worker custody release")
        owner = mount(*spec)
        assert pread(target / "alpha", 0, GRAIN) == b"\x81" * GRAIN
        print("PASS: abandoned posted WRITE holds custody and cannot replace acknowledged bytes", flush=True)

        namespace, retirement, payload, _ = selected_offsets(member)
        byte = replace_byte(member, payload + GRAIN - 1)
        expect_io({errno.EIO}, lambda: pread(target / "alpha", 0, 1))
        assert pread(target / "beta", 0, 16) == b"B" * 16
        replace_byte(member, payload + GRAIN - 1, byte)
        assert pread(target / "alpha", 0, 1) == b"\x81"

        copies = [pread(member, offset, FRAME) for offset in COPIES]
        byte = replace_byte(member, retirement)
        fd = os.open(target / "alpha", os.O_RDONLY)
        try:
            expect_io({errno.EIO}, lambda: os.fsync(fd))
        finally:
            os.close(fd)
        assert [pread(member, offset, FRAME) for offset in COPIES] == copies
        unmount(target, owner)
        refuse_mount(spec, b"verify selected overwrite arena metadata")
        assert [pread(member, offset, FRAME) for offset in COPIES] == copies
        replace_byte(member, retirement, byte)
        byte = replace_byte(member, namespace)
        refuse_mount(spec, b"verify selected overwrite arena metadata")
        assert [pread(member, offset, FRAME) for offset in COPIES] == copies
        replace_byte(member, namespace, byte)
        owner = mount(*spec)
        assert pread(target / "alpha", 0, GRAIN) == b"\x81" * GRAIN
        unmount(target, owner)
        print("PASS: damaged live payload, retirement index, and inherited namespace cannot return older bytes", flush=True)

        for stage, written, expected in (("witness", 0x83, 0x81), ("one-normal", 0x84, 0x84)):
            arm, ready = scratch / f"arm-{stage}", scratch / f"ready-{stage}"
            env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE=stage,
                       TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                       TIDEFS_ARENA_QA_MEMBER=str(member))
            owner = mount(*spec, env=env)
            before = pread(member, COPIES[0], FRAME)
            assert all(pread(member, offset, FRAME) == before for offset in COPIES)
            arm.touch()
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as threads:
                request = threads.submit(overwrite, target / "alpha", written)
                try:
                    until(lambda: ready.exists() or request.done(), f"{stage} publication cut")
                    assert not request.done(), f"missed {stage} cut: {request.exception()!r}"
                    a, b, witness = [pread(member, offset, FRAME) for offset in COPIES]
                    assert word(witness, 40) == word(before, 40) + 1
                    if stage == "witness":
                        assert a == b == before
                    else:
                        assert (a, b) in ((witness, before), (before, witness))
                finally:
                    kill_owner(target, owner)
                expect_io({errno.ENOTCONN, errno.EIO}, lambda: request.result(timeout=6))
            if stage == "one-normal":
                # Both roots still exist. A bad winner must not turn its
                # intact predecessor into an otherwise successful mount.
                winner = ARENA + word(witness, 48) * FRAME
                byte = replace_byte(member, winner)
                refuse_mount(spec, b"verify selected overwrite arena root")
                assert [pread(member, offset, FRAME) for offset in COPIES] == [a, b, witness]
                replace_byte(member, winner, byte)
            owner = mount(*spec)
            assert pread(target / "alpha", 0, GRAIN) == bytes([expected]) * GRAIN
            assert pread(target / "beta", 0, GRAIN) == b"B" * GRAIN
            unmount(target, owner)
            print(f"PASS: process cut at {stage} recovers exact bytes 0x{expected:02x}", flush=True)

        # Use fresh media so the progress probe has pre-existing space credits.
        write.terminate()
        write.wait(timeout=6)
        (sockets / "arena-write.sock").unlink()
        spec = (scratch / "parallel-member", scratch / "parallel-mount", "arena-qa-parallel",
                "21" * 16, "22" * 16, "23" * 16)
        member, target, name, pool, dev, dataset = spec
        target.mkdir()
        subprocess.run([binaries / "tidefs-arena-seed", member, name, pool, dev, dataset, "12"],
                       input=KEY, check=True, timeout=6)
        other = mount(*pools[1][0])
        alpha, beta = target / "alpha", target / "beta"

        for stage, payload in (("body", 0xc1), ("witness", 0xd1)):
            arm, ready, release = (scratch / f"progress-{stage}-{marker}" for marker in ("arm", "ready", "release"))
            env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE=stage,
                       TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                       TIDEFS_ARENA_QA_MEMBER=str(member), TIDEFS_ARENA_QA_RELEASE=str(release))
            if stage == "body":
                write = spawn("tidefs-arena-host", ["write", sockets, locks, 3, 2], env=env)
                until((sockets / "arena-write.sock").is_socket, "parallel WRITE endpoint")
            owner = mount(*spec, env=env if stage == "witness" else None)
            before = pread(member, COPIES[0], FRAME)
            arm.touch()
            with concurrent.futures.ThreadPoolExecutor(max_workers=4) as threads:
                held = threads.submit(overwrite, alpha, payload)
                try:
                    until(lambda: ready.exists() or held.done(), f"held {stage}")
                    assert not held.done(), f"missed {stage} hold: {held.exception()!r}"
                    alpha_sync = threads.submit(sync_file, alpha)
                    read = threads.submit(pread, beta, 0, 3)
                    assert read.result(timeout=3) == (b"BBB" if stage == "body" else b"\xc2" * 3)
                    independent = threads.submit(overwrite, beta, payload + 1)
                    if stage == "body":
                        independent.result(timeout=3)
                        assert pread(beta, 0, GRAIN) == b"\xc2" * GRAIN
                    else:
                        # Observe the actual host's write to an unselected
                        # grain; a queued request alone cannot pass this gate.
                        until(lambda: any(pread(member, DATA + grain * GRAIN, GRAIN) == b"\xd2" * GRAIN
                                          for grain in range(2, 12)) or independent.done(), "separate placed body")
                        assert not independent.done(), f"independent write settled: {independent.exception()!r}"
                        assert all(pread(member, offset, FRAME) == before for offset in COPIES[:2])
                        unrelated = threads.submit(overwrite, second / "beta", 0xe1)
                        unrelated.result(timeout=3)
                        assert pread(second / "beta", 0, 1) == b"\xe1"
                    expect_io({errno.EAGAIN}, lambda: pread(alpha, 0, 1))
                    assert not held.done() and not alpha_sync.done()
                finally:
                    arm.unlink(missing_ok=True)
                    release.touch()
                held.result(timeout=6)
                independent.result(timeout=6)
                alpha_sync.result(timeout=6)
            assert pread(alpha, 0, GRAIN) == bytes([payload]) * GRAIN
            assert pread(beta, 0, GRAIN) == bytes([payload + 1]) * GRAIN
            unmount(target, owner)
            print(f"PASS: independent mounted body progress while first {stage} is held; exact acknowledgements", flush=True)
        unmount(second, other)

        # Two grains stay retained. Alpha uses two births so its first
        # replacement can retire. Beta takes the final free grain.
        spec = (scratch / "pressure-member", scratch / "pressure-mount", "arena-qa-pressure",
                "31" * 16, "32" * 16, "33" * 16)
        member, target, name, pool, dev, dataset = spec
        target.mkdir()
        subprocess.run([binaries / "tidefs-arena-seed", member, name, pool, dev, dataset, "5"],
                       input=KEY, check=True, timeout=6)
        arm, ready, release = (scratch / f"pressure-{marker}" for marker in ("arm", "ready", "release"))
        env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE="witness",
                   TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                   TIDEFS_ARENA_QA_MEMBER=str(member), TIDEFS_ARENA_QA_RELEASE=str(release))
        owner = mount(*spec, env=env)
        alpha, beta = target / "alpha", target / "beta"
        overwrite(alpha, 0x71)
        overwrite(alpha, 0x72)
        arm.touch()
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as threads:
            beta_write = threads.submit(overwrite, beta, 0x73)
            try:
                until(lambda: ready.exists() or beta_write.done(), "last free grain in publication")
                assert not beta_write.done()
                old, other, witness = [pread(member, offset, FRAME) for offset in COPIES]
                assert old == other and word(witness, 40) == word(old, 40) + 1
                assert allocation_state(member, old, 2) == 2
                assert allocation_state(member, witness, 2) == 0
                alpha_write = threads.submit(overwrite, alpha, 0x74)

                def waiting_for_grain():
                    if alpha_write.done():
                        raise AssertionError(f"write failed before credit was returned: {alpha_write.exception()!r}")
                    try:
                        assert pread(alpha, 0, 1) == b"r"
                        return False
                    except BlockingIOError:
                        return True

                until(waiting_for_grain, "pending write while Pool has no free grain")
                assert pread(member, DATA + 2 * GRAIN, GRAIN) == b"q" * GRAIN
                assert pread(member, DATA + 3 * GRAIN, GRAIN) == b"r" * GRAIN
                assert pread(member, DATA + 4 * GRAIN, GRAIN) == b"s" * GRAIN
                assert not alpha_write.done()
            finally:
                arm.unlink(missing_ok=True)
                release.touch()
            beta_write.result(timeout=6)
            alpha_write.result(timeout=6)
        assert pread(alpha, 0, GRAIN) == b"t" * GRAIN
        assert pread(beta, 0, GRAIN) == b"s" * GRAIN
        assert pread(member, DATA + 2 * GRAIN, GRAIN) == b"t" * GRAIN
        unmount(target, owner)
        owner = mount(*spec)
        assert pread(alpha, 0, GRAIN) == b"t" * GRAIN
        assert pread(beta, 0, GRAIN) == b"s" * GRAIN
        assert pread(member, DATA, GRAIN) == b"A" * GRAIN
        assert pread(member, DATA + GRAIN, GRAIN) == b"B" * GRAIN
        unmount(target, owner)
        print("PASS: a write at zero free grains waits for selected retirement, without retry", flush=True)
        for index, stage in enumerate(("witness", "one-normal")):
            spec = (scratch / f"fold-{stage}", scratch / f"mount-fold-{stage}", f"arena-qa-fold-{stage}",
                    f"{0x41 + index:02x}" * 16, "45" * 16, "46" * 16)
            member, target, name, pool, dev, dataset = spec
            target.mkdir()
            subprocess.run([binaries / "tidefs-arena-seed", member, name, pool, dev, dataset, "5"],
                           input=KEY, check=True, timeout=6)
            arm, ready = (scratch / f"fold-{stage}-{marker}" for marker in ("arm", "ready"))
            env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE=stage,
                       TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                       TIDEFS_ARENA_QA_MEMBER=str(member))
            owner = mount(*spec, env=env)
            overwrite(target / "alpha", 0x71)
            overwrite(target / "alpha", 0x72)
            arm.touch()
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as threads:
                request = threads.submit(overwrite, target / "beta", 0x73)
                try:
                    until(lambda: ready.exists() or request.done(), f"combined {stage} cut")
                    assert not request.done()
                    a, b, witness = [pread(member, offset, FRAME) for offset in COPIES]
                    assert allocation_state(member, witness, 2) == 0
                    assert any(allocation_state(member, copy, 2) == 2 for copy in (a, b))
                    assert (a == b) == (stage == "witness")
                finally:
                    kill_owner(target, owner)
                expect_io({errno.ENOTCONN, errno.EIO}, lambda: request.result(timeout=6))
            owner = mount(*spec)
            normal = pread(member, COPIES[0], FRAME)
            expected = 0 if stage == "one-normal" else 2
            assert allocation_state(member, normal, 2) == expected
            assert pread(target / "alpha", 0, GRAIN) == b"r" * GRAIN
            assert pread(target / "beta", 0, GRAIN) == (b"s" if expected == 0 else b"B") * GRAIN
            assert pread(member, DATA + 2 * GRAIN, GRAIN) == b"q" * GRAIN
            unmount(target, owner)
            print(f"PASS: process cut at combined {stage} selects the exact body and retirement together", flush=True)
    finally:
        for target in reversed(mounted):
            if os.path.ismount(target):
                subprocess.run(["umount", "-l", str(target)], timeout=6, check=True)
        for proc in reversed(children):
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=6)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", required=True, type=pathlib.Path)
    parser.add_argument("--disposable-host", required=True)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--live-write", action="store_true", help="check experimental ordinary WRITE and dirty close")
    modes.add_argument("--write-contract", action="store_true", help="trace Linux WRITE, FSYNC and close requests")
    modes.add_argument("--full-rows", type=pathlib.Path, metavar="BASELINE_MOUNT",
                       help="resume a full arena populated by this prior QA mount binary")
    modes.add_argument("--wide-wire", action="store_true", help="trace aligned two-grain direct writes")
    modes.add_argument("--wide-commit", action="store_true", help="exercise one two-grain publication and its cuts")
    modes.add_argument("--mixed-admission", choices=("eagain", "park"), help="exercise mixed concurrent wide and narrow writes")
    modes.add_argument("--split-post", action="store_true", help="exercise partial acceptance by the host WRITE service")
    modes.add_argument("--whole-post", action="store_true", help="exercise whole-request host admission and publication")
    args = parser.parse_args()
    if os.geteuid() != 0 or args.disposable_host != os.uname().nodename:
        parser.error("requires root on the named disposable host")
    with tempfile.TemporaryDirectory(prefix="tidefs-arena-", dir="/tmp") as directory:
        baseline = args.full_rows.resolve(strict=True) if args.full_rows else None
        run(args.bin_dir.resolve(strict=True), pathlib.Path(directory), args.write_contract, args.live_write, baseline, args.wide_wire, args.wide_commit, args.mixed_admission, args.split_post, args.whole_post)


if __name__ == "__main__":
    main()
