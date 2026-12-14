#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the private compact reader on real FUSE and the shared READ lane."""

import argparse
import errno
import hashlib
import os
import pathlib
import socket
import subprocess as sp
import sys
import tempfile
import time

KEY = bytes(range(32))
GRAIN = 1 << 17
DATA = (1 << 20) + (16_384 << 12)
DELTA = (1 << 20) + (4 << 12)
READ = """
import os, sys
try:
    with open(sys.argv[1], 'rb', buffering=0) as f:
        data = os.pread(f.fileno(), int(sys.argv[3]), int(sys.argv[2]))
except OSError as e:
    print(e.errno, file=sys.stderr)
    sys.exit(1)
sys.stdout.buffer.write(data)
"""


def until(check, label):
    end = time.monotonic() + 3
    while not check():
        assert time.monotonic() < end, label
        time.sleep(0.005)


def mounted(path):
    return sp.run(["mountpoint", "-q", path], check=False).returncode == 0



def attached(path):
    # mountpoint(1) can fail to stat a FUSE mount after its server dies.
    return any(row.split()[4] == os.fsencode(path) for row in
               pathlib.Path("/proc/self/mountinfo").read_bytes().splitlines())

def exact(proc, expected):
    out, err = proc.communicate(timeout=3)
    assert (proc.returncode, out, err) == (0, expected, b""), (proc.returncode, out[:32], err)


def fails(proc, error):
    out, err = proc.communicate(timeout=3)
    assert (proc.returncode, out, err) == (1, b"", f"{error}\n".encode()), (proc.returncode, out[:32], err)


def digest(path):
    with path.open("rb") as member:
        return hashlib.file_digest(member, "sha256").hexdigest()


def mutate(path, offset):
    with path.open("r+b", buffering=0) as member:
        prior = os.pread(member.fileno(), 1, offset)
        assert len(prior) == 1
        assert os.pwrite(member.fileno(), bytes([prior[0] ^ 1]), offset) == 1
        os.fsync(member.fileno())


def run(binaries, scratch, cap):
    sockets, locks = (scratch / name for name in ("sockets", "locks"))
    for directory in (sockets, locks):
        directory.mkdir(mode=0o700)
    a, b = [scratch / name for name in ("a", "b")]
    for target in (a, b):
        target.mkdir()
    ma, mb = (scratch / name for name in ("ma", "mb"))
    ida, idb = [tuple(f"{byte:02x}" * 16 for byte in values) for values in ((1, 2, 3), (4, 5, 6))]
    names = {a: "compact-qa-a", b: "compact-qa-b"}
    processes = []
    log = (scratch / "children.log").open("w+b")

    def launch(program, *args, provided_key=False, title=None):
        binary = binaries / program
        proc = sp.Popen([title or binary, *map(str, args)], executable=binary,
                        stdin=sp.PIPE if provided_key else sp.DEVNULL, stdout=log, stderr=log)
        processes.append(proc)
        if provided_key:
            proc.stdin.write(KEY)
            proc.stdin.close()
            proc.stdin = None
        return proc

    def start_mount(member, target, ids, valid=True):
        title = f"tidefsd {names[target]}"
        proc = launch("tidefs-compact-qa-mount", member, target, locks, sockets,
                      names[target], *ids, provided_key=True, title=title)
        if not valid:
            assert proc.wait(timeout=3) != 0 and not mounted(target)
            return proc
        until(lambda: proc.poll() is not None or mounted(target), "compact mount startup")
        assert proc.poll() is None
        assert pathlib.Path(f"/proc/{proc.pid}/cmdline").read_bytes().split(b"\0")[0] == title.encode()
        return proc

    def read(target, name, offset=0, size=1):
        proc = sp.Popen([sys.executable, "-c", READ, target / name, str(offset), str(size)],
                        stdout=sp.PIPE, stderr=sp.PIPE)
        processes.append(proc)
        return proc

    def unmount(target, proc):
        sp.run(["umount", target], check=True, timeout=4)
        assert proc.wait(timeout=4) == 0

    try:
        for member, ids, mode in ((ma, ida, "delta"), (mb, idb, "base")):
            assert launch("tidefs-compact-qa-media", "seed", member, *ids, mode, provided_key=True).wait(timeout=4) == 0
        before = (digest(ma), digest(mb))
        worker = launch("tidefs-compact-qa-media", "read", sockets, locks, cap, *ida[:2], 3, scratch)
        until(lambda: (sockets / "arena-read.sock").exists(), "shared READ startup")
        left = start_mount(ma, a, ida)
        right = start_mount(mb, b, idb)
        assert set(os.listdir(a)) == {"alpha", "beta"}
        assert "ro" in sp.check_output(["findmnt", "-n", "-o", "OPTIONS", "--mountpoint", a],
                                       text=True).strip().split(",")
        try:
            flags = os.open(a / "alpha", os.O_RDWR)
        except OSError as error:
            assert error.errno == errno.EROFS
        else:
            os.close(flags)
            raise AssertionError("compact adapter admitted a writable open")
        held = read(a, "alpha", size=GRAIN)
        until(lambda: (scratch / "started").exists(), "first READ did not reach host worker")
        assert held.poll() is None
        other = read(a, "beta", size=GRAIN)
        if cap == 2:
            exact(other, b"C" * GRAIN)
        else:
            fails(other, errno.EAGAIN)
        exact(read(b, "alpha", size=GRAIN), b"A" * GRAIN)
        assert held.poll() is None
        (scratch / "release").touch(exist_ok=False)
        exact(held, b"X" * GRAIN)
        exact(read(a, "alpha", GRAIN, GRAIN), b"B" * GRAIN)
        exact(read(a, "alpha", GRAIN + 13, 4097), b"B" * 4097)
        exact(read(a, "alpha", 2 * GRAIN), b"")
        exact(read(a, "beta", size=GRAIN), b"C" * GRAIN)
        assert (digest(ma), digest(mb)) == before
        print(f"PASS cap={cap}: held selected-delta READ; same-Pool {'progress' if cap == 2 else 'EAGAIN'}; other Pool progresses", flush=True)
        unmount(a, left)
        unmount(b, right)
        if cap != 2:
            return
        assert not (locks / ida[0]).exists()
        start_mount(ma, a, (*ida[:2], idb[2]), valid=False)
        assert not mounted(a)
        left = start_mount(ma, a, ida)
        exact(read(a, "alpha", size=GRAIN), b"X" * GRAIN)
        mutate(ma, DATA + 3 * GRAIN)
        fails(read(a, "alpha"), errno.EIO)
        exact(read(a, "beta", size=GRAIN), b"C" * GRAIN)
        unmount(a, left)
        start_mount(ma, a, ida, valid=False)
        mutate(ma, DATA + 3 * GRAIN)
        assert digest(ma) == before[0]
        # Birth 0 is referenced by the retained view, not live alpha.
        mutate(ma, DATA)
        start_mount(ma, a, ida, valid=False)
        mutate(ma, DATA)
        mutate(ma, DELTA)
        start_mount(ma, a, ida, valid=False)
        mutate(ma, DELTA)
        assert digest(ma) == before[0]
        left = start_mount(ma, a, ida)
        exact(read(a, "alpha", size=GRAIN), b"X" * GRAIN)
        unmount(a, left)
        print("PASS selected payload damage gives EIO; cold live, retained, or delta damage refuses; repaired exact image mounts", flush=True)

        # Observe a real socket EOF after admission, not a local send error.
        (scratch / "started").unlink()
        (scratch / "release").unlink()
        left = start_mount(ma, a, ida)
        held = read(a, "alpha")
        until(lambda: (scratch / "started").exists(), "READ not admitted before worker death")
        worker.kill()
        assert worker.wait(timeout=3) != 0
        fails(held, errno.EIO)
        fails(read(a, "beta"), errno.EIO)
        sp.run(["umount", a], check=True, timeout=4)
        left.wait(timeout=4)
        assert not mounted(a)
        (sockets / "arena-read.sock").unlink()
        worker = launch("tidefs-compact-qa-media", "read", sockets, locks, cap)
        until(lambda: (sockets / "arena-read.sock").exists(), "READ service restart")
        left = start_mount(ma, a, ida)
        exact(read(a, "alpha", size=GRAIN), b"X" * GRAIN)
        unmount(a, left)
        assert (digest(ma), digest(mb)) == before
        print("PASS admitted READ EOF fences mount; new claim recovers exact bytes", flush=True)
    except BaseException:
        log.seek(0)
        sys.stderr.buffer.write(log.read())
        raise
    finally:
        for proc in reversed(processes):
            if proc.poll() is None:
                proc.kill()
        for proc in reversed(processes):
            proc.wait(timeout=3)
        for target in (a, b):
            if attached(target):
                sp.run(["umount", "--lazy", "--no-canonicalize", target], check=True, timeout=4)
        log.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=pathlib.Path, required=True)
    parser.add_argument("--disposable-host", required=True)
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    for cap in (2, 1):
        with tempfile.TemporaryDirectory(prefix="compact-read-") as temp:
            run(args.bin_dir.resolve(), pathlib.Path(temp), cap)


if __name__ == "__main__":
    main()
