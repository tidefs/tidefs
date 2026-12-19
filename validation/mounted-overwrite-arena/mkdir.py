#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the bounded root mkdir on a disposable Linux mount."""

import argparse
import concurrent.futures
import ctypes
import errno
import os
import pathlib
import signal
import stat
import subprocess
import tempfile

from run import ARENA, COPIES, DATA, FRAME, GRAIN, KEY, expect_io, overwrite, pread, replace_byte, until, word


def run(bins, work):
    shim = work / "cut.so"
    subprocess.run(["cc", "-std=gnu11", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
                    "-o", shim, pathlib.Path(__file__).with_name("cut.c"), "-ldl"], check=True, timeout=10)
    run_cases(bins, work, shim, ("ack", "witness", "one-normal", "held-pair"), "held-pair")
    for stage in ("mixed-ack", "mixed-witness", "mixed-bad-body", "mixed-one-normal"):
        scratch = work / stage
        scratch.mkdir()
        run_cases(bins, scratch, shim, (stage,), stage)


def run_cases(bins, work, shim, stages, held):
    locks, sockets = work / "locks", work / "sockets"
    locks.mkdir(mode=0o700)
    sockets.mkdir(mode=0o700)
    pair = work / held
    pair.mkdir()
    arm, release = pair / "arm", pair / "release"
    first, second = pair / "first", pair / "second"
    pair_env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE="held-pair",
                    TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_RELEASE=str(release),
                    TIDEFS_ARENA_QA_READY=str(first), TIDEFS_ARENA_QA_READY_PEER=str(second),
                    TIDEFS_ARENA_QA_MEMBER=str(pair / "member"))
    hosts = []
    try:
        for lane in ("read", "write"):
            proc = subprocess.Popen([bins / "tidefs-arena-host", lane, sockets, locks, "3", "2"],
                                    env=pair_env if lane == "write" else None)
            hosts.append(proc)
            sock = sockets / f"arena-{lane}.sock"
            until(lambda: sock.is_socket() or proc.poll() is not None, f"{lane} ready")
            assert proc.poll() is None
        for index, stage in enumerate(stages):
            case(bins, work, locks, sockets, shim, index, stage)
    finally:
        for proc in reversed(hosts):
            if proc.poll() is None:
                proc.terminate()
            try:
                proc.wait(timeout=6)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=6)


def case(bins, work, locks, sockets, shim, index, stage):
    base = work / stage
    base.mkdir(exist_ok=True)
    member, mount = base / "member", base / "mnt"
    mount.mkdir()
    arm, ready = base / "arm", base / "ready"
    name = f"arena-qa-mkdir-{stage}"
    ids = [f"{index * 4 + i:02x}" * 16 for i in (0x51, 0x52, 0x53)]
    subprocess.run([bins / "tidefs-arena-seed", member, name, *ids, "4"], input=KEY, check=True, timeout=10)
    owner = None

    def start(env=None):
        nonlocal owner
        binary = bins / "tidefs-arena-mount"
        owner = subprocess.Popen([f"tidefsd {name}", member, mount, locks, sockets, name, *ids],
                                 executable=binary, stdin=subprocess.PIPE, env=env)
        with owner.stdin:
            owner.stdin.write(KEY)
        until(lambda: os.path.ismount(mount) or owner.poll() is not None, f"mount {name}")
        assert owner.poll() is None
        assert pathlib.Path(f"/proc/{owner.pid}/cmdline").read_bytes().split(b"\0")[0] == f"tidefsd {name}".encode()

    def mounted():
        # stat/ismount can no longer identify FUSE after the owner dies.
        return any(line.split()[4] == str(mount) for line in pathlib.Path("/proc/self/mountinfo").read_text().splitlines())

    def detach(kill=False):
        nonlocal owner
        if kill and owner.poll() is None:
            owner.kill()
            assert owner.wait(timeout=6) == -signal.SIGKILL
        if mounted():
            subprocess.run(["umount", *(["-l"] if kill else []), mount], check=True, timeout=6)
        assert owner.wait(timeout=6) == (-signal.SIGKILL if kill else 0)
        owner = None

    def check_files():
        for path, byte in (("alpha", b"A"), ("beta", b"B")):
            assert pread(mount / path, 0, GRAIN) == byte * GRAIN
        assert pread(member, DATA, 4 * GRAIN) == b"A" * GRAIN + b"B" * GRAIN + bytes(2 * GRAIN)

    earlier = [f"a{i:02d}-" + "x" * 251 for i in range(12)] if stage != "ack" else []
    child_name = "z" * 255

    def check_directory():
        child = (mount / child_name).stat()
        parent = mount.stat()
        assert stat.S_ISDIR(child.st_mode) and stat.S_IMODE(child.st_mode) == 0o750
        assert (child.st_ino, child.st_nlink, child.st_uid, child.st_gid) == (4 + len(earlier), 2, os.getuid(), os.getgid())
        assert (parent.st_nlink, parent.st_mtime_ns, parent.st_ctime_ns) == (3 + len(earlier), child.st_mtime_ns, child.st_ctime_ns)
        assert (mount / child_name / "..").stat().st_ino == parent.st_ino and not os.listdir(mount / child_name)
        return parent.st_mtime_ns, parent.st_ctime_ns, child.st_mtime_ns, child.st_ctime_ns

    def sync(path, whole=False):
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            if whole:
                libc = ctypes.CDLL(None, use_errno=True)
                if libc.syncfs(fd) != 0:
                    error = ctypes.get_errno()
                    raise OSError(error, os.strerror(error))
            else:
                os.fsync(fd)
        finally:
            os.close(fd)

    def name_index(choice):
        # Observe the actual selected index and immutable leaf references;
        # Rust mount recovery, not this decoder, authorizes the graph.
        root = pread(member, ARENA + word(choice, 48) * FRAME, FRAME)
        assert root[64:72] == b"TIDAROT2"
        index_page = pread(member, ARENA + word(root, 168) * FRAME, FRAME)
        assert index_page[72:80] == b"TIDARIX1"
        count = word(index_page, 80)
        return [index_page[i:i+312] for i in range(88, 88 + count * 312, 312)]

    expected = {"alpha", "beta", *earlier}
    try:
        env = dict(os.environ, LD_PRELOAD=str(shim), TIDEFS_ARENA_QA_STAGE=stage,
                   TIDEFS_ARENA_QA_ARM=str(arm), TIDEFS_ARENA_QA_READY=str(ready),
                   TIDEFS_ARENA_QA_MEMBER=str(member))
        bad_body = stage == "mixed-bad-body"
        if stage.startswith("mixed-"):
            env.update(TIDEFS_ARENA_QA_STAGE=stage.removeprefix("mixed-"),
                       TIDEFS_ARENA_QA_INGRESS=str(base / "ingress"),
                       TIDEFS_ARENA_QA_PEER=str(sockets / "arena-write.sock"))
        if bad_body:
            env.update(TIDEFS_ARENA_QA_STAGE="witness", TIDEFS_ARENA_QA_RELEASE=str(base / "verify"))
        start(env)
        for name_before in earlier:
            (mount / name_before).mkdir()
        before = pread(member, COPIES[0], FRAME)
        assert len(name_index(before)) == 1
        assert all(pread(member, offset, FRAME) == before for offset in COPIES)
        assert set(os.listdir(mount)) == expected and mount.stat().st_nlink == 2 + len(earlier)
        check_files()
        arm.touch()
        stamp = None
        if stage.startswith("mixed-"):
            first, second, release, ingress = (base / n for n in ("first", "second", "release", "ingress"))
            targets = (mount / "alpha", mount / "beta")
            cut = stage != "mixed-ack"
            with concurrent.futures.ThreadPoolExecutor(max_workers=3) as threads:
                writes = [threads.submit(overwrite, target, tag) for target, tag in zip(targets, (0xc1, 0xd2))]
                try:
                    until(lambda: (first.exists() and second.exists()) or any(w.done() for w in writes),
                          "two file bodies paused in host WRITE workers")
                    assert not any(w.done() for w in writes)
                    request = threads.submit((mount / child_name).mkdir, mode=0o777)
                    until(lambda: ingress.exists() or request.done(), "mkdir held at FUSE ingress")
                    assert ingress.exists() and not request.done(), repr(request.exception()) if request.done() else ""
                    release.touch()
                    if cut:
                        until(lambda: ready.exists() or request.done(), "mixed selector cut")
                        assert ready.exists() and not request.done() and not any(w.done() for w in writes)
                        a, b, witness = [pread(member, offset, FRAME) for offset in COPIES]
                        assert word(witness, 40) == word(before, 40) + 1 and len(name_index(witness)) == 2
                        if stage == "mixed-witness" or bad_body:
                            assert a == b == before
                        else:
                            assert (a, b) in ((witness, before), (before, witness))
                        if bad_body:
                            offsets = [DATA + g * GRAIN for g in (2, 3)]
                            second_body, = [off for off in offsets if pread(member, off, GRAIN) == b"\xd2" * GRAIN]
                            replace_byte(member, second_body)
                            (base / "verify").touch()
                        else:
                            detach(kill=True)
                finally:
                    release.touch()
                    if bad_body:
                        (base / "verify").touch()
                if cut:
                    for pending in [request, *writes]:
                        errs = {errno.EIO} if bad_body else {errno.ENOTCONN, errno.EIO, errno.ECONNABORTED}
                        expect_io(errs, lambda: pending.result(timeout=6))
                    if bad_body:
                        assert [pread(member, off, FRAME) for off in COPIES] == [before, before, witness]
                        detach(kill=True)
                else:
                    for pending in [request, *writes]:
                        pending.result(timeout=6)
            if not cut:
                selected = pread(member, COPIES[0], FRAME)
                assert word(selected, 40) == word(before, 40) + 1
                assert all(pread(member, offset, FRAME) == selected for offset in COPIES)
                assert len(name_index(selected)) == 2
                sync(mount, whole=True)
                detach(kill=True)
            if stage == "mixed-one-normal":
                # Damage a new leaf reachable only from the winning index.
                leaf = word(name_index(witness)[-1], 256)
                damaged = ARENA + leaf * FRAME
                old_byte = replace_byte(member, damaged)
                try:
                    refused = subprocess.run([f"tidefsd {name}", member, mount, locks, sockets, name, *ids],
                                             executable=bins / "tidefs-arena-mount", input=KEY,
                                             capture_output=True, timeout=6)
                    assert refused.returncode != 0 and b"arena name leaf" in refused.stderr, refused.stderr
                    assert [pread(member, offset, FRAME) for offset in COPIES] == [a, b, witness]
                finally:
                    replace_byte(member, damaged, old_byte)
            start()
            new = stage not in ("mixed-witness", "mixed-bad-body")
            assert set(os.listdir(mount)) == expected | ({child_name} if new else set())
            if new:
                check_directory()
            else:
                assert mount.stat().st_nlink == 2 + len(earlier)
            assert pread(mount / "alpha", 0, GRAIN) == bytes([0xc1 if new else 0x41]) * GRAIN
            assert pread(mount / "beta", 0, GRAIN) == bytes([0xd2 if new else 0x42]) * GRAIN
            assert pread(member, DATA, 2 * GRAIN) == b"A" * GRAIN + b"B" * GRAIN
            detach()
            print(f"PASS: {stage}; one mixed selection, exact cold names and both file bodies", flush=True)
            return
        if stage == "held-pair":
            first, second, release = base / "first", base / "second", base / "release"
            targets = (mount / "alpha", mount / "beta")
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as threads:
                writes = [threads.submit(overwrite, target, tag) for target, tag in zip(targets, (0xc1, 0xd2))]
                try:
                    until(lambda: (first.exists() and second.exists()) or any(w.done() for w in writes),
                          "two file bodies paused in host WRITE workers")
                    assert not any(w.done() for w in writes)
                    assert [pread(member, offset, FRAME) for offset in COPIES] == [before] * 3
                    (mount / child_name).mkdir(mode=0o777)
                    stamp = check_directory()
                    now = pread(member, COPIES[0], FRAME)
                    assert word(now, 40) == word(before, 40) + 1 and len(name_index(now)) == 2
                    assert not any(w.done() for w in writes)
                    # A read of an inode with its own pending write waits
                    # for that write. Inspect media without imposing a
                    # disjoint-read contract on these two inodes.
                    assert pread(member, DATA, 4 * GRAIN) == b"A" * GRAIN + b"B" * GRAIN + bytes(2 * GRAIN)
                finally:
                    release.touch()
                for write in writes:
                    write.result(timeout=8)
            now = pread(member, COPIES[0], FRAME)
            assert word(now, 40) == word(before, 40) + 3
            sync(mount, whole=True)
            detach(kill=True)
            start()
            assert check_directory() == stamp and set(os.listdir(mount)) == expected | {child_name}
            assert pread(mount / "alpha", 0, GRAIN) == b"\xc1" * GRAIN
            assert pread(mount / "beta", 0, GRAIN) == b"\xd2" * GRAIN
            assert pread(member, DATA, 2 * GRAIN) == b"A" * GRAIN + b"B" * GRAIN
            detach()
            print("PASS: mkdir split selects while both host WRITE grants are held; exact cold names and bytes", flush=True)
            return
        if stage == "ack":
            (mount / child_name).mkdir(mode=0o777)
            stamp = check_directory()
            sync(mount)
            sync(mount, whole=True)
            after = pread(member, COPIES[0], FRAME)
            assert all(pread(member, offset, FRAME) == after for offset in COPIES)
            assert word(after, 40) == word(before, 40) + 1
            expect_io({errno.EEXIST}, lambda: (mount / child_name).mkdir())
            expect_io({errno.EOPNOTSUPP}, lambda: (mount / child_name / "nested").mkdir())
            assert all(pread(member, offset, FRAME) == after for offset in COPIES)
            detach(kill=True)
        else:
            file_fd = os.open(mount / "beta", os.O_RDONLY)
            with concurrent.futures.ThreadPoolExecutor(max_workers=1) as threads:
                pending = threads.submit((mount / child_name).mkdir, mode=0o777)
                try:
                    until(lambda: ready.exists() or pending.done(), f"{stage} cut")
                    assert not pending.done(), repr(pending.exception())
                    a, b, witness = [pread(member, offset, FRAME) for offset in COPIES]
                    assert word(witness, 40) == word(before, 40) + 1
                    if stage == "witness":
                        assert a == b == before
                    else:
                        assert (a, b) in ((witness, before), (before, witness))
                    assert len(name_index(witness)) == 2
                    # No new path walk while Linux holds the parent directory
                    # lock for mkdir. Exercise a file opened before that lock.
                    assert os.pread(file_fd, GRAIN, 0) == b"B" * GRAIN
                finally:
                    os.close(file_fd)
                    detach(kill=True)
                expect_io({errno.ENOTCONN, errno.EIO, errno.ECONNABORTED}, lambda: pending.result(timeout=6))
        start()
        check_files()
        if stage != "witness":
            current = check_directory()
            if stamp is not None:
                assert current == stamp
            assert set(os.listdir(mount)) == expected | {child_name}
        else:
            assert set(os.listdir(mount)) == expected and mount.stat().st_nlink == 2 + len(earlier)
        if stage == "ack":
            # Opposing ranges and a shared 252-byte prefix exercise full
            # byte fences, including insertion before the first edge.
            names = [f"a{i:02d}" + "x" * 252 for i in range(40)]
            names += ["y" * 252 + f"{i:03d}" for i in range(41)]
            ordered = names[::2] + list(reversed(names[1::2]))
            expected.add(child_name)
            inodes = {child_name: 4}
            for i, name_next in enumerate(ordered, start=5):
                choice_before = pread(member, COPIES[0], FRAME)
                edges_before = name_index(choice_before)
                (mount / name_next).mkdir()
                edges_after = name_index(pread(member, COPIES[0], FRAME))
                assert len(set(edges_before) - set(edges_after)) == 1
                assert len(edges_after) in (len(edges_before), len(edges_before) + 1)
                inodes[name_next] = i
                expected.add(name_next)
                if len(expected) in (66, 84):
                    sync(mount, whole=True)
                    assert set(os.listdir(mount)) == expected
                    assert mount.stat().st_nlink == len(expected)
                    check_files()
            assert len(expected) == 84 and max(map(len, expected)) == 255
            full = [pread(member, offset, FRAME) for offset in COPIES]
            expect_io({errno.ENOSPC}, lambda: (mount / "overflow").mkdir())
            assert full == [pread(member, offset, FRAME) for offset in COPIES]
            detach(kill=True)
            start()
            assert mount.stat().st_nlink == 84 and set(os.listdir(mount)) == expected
            assert all((mount / n).stat().st_ino == ino for n, ino in inodes.items())
            assert not (mount / "overflow").exists()
            check_files()
            sync(mount)
            print("PASS: 64 turns plus saturation, 255-byte names, one changed leaf per insert, cold identities", flush=True)
        detach()
        print(f"PASS: {stage}; exact mounted recovery, original file bytes, metadata and selector", flush=True)
    finally:
        if owner is not None:
            if owner.poll() is None:
                owner.kill()
            if mounted():
                subprocess.run(["umount", "-l", mount], check=True, timeout=6)
            owner.wait(timeout=6)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    if os.getuid() != 0 or args.disposable_host != os.uname().nodename:
        parser.error("requires root on the named disposable host")
    os.umask(0o027)
    with tempfile.TemporaryDirectory(prefix="cases-", dir=args.bin_dir.parent) as temp:
        run(args.bin_dir.resolve(strict=True), pathlib.Path(temp))


if __name__ == "__main__":
    main()
