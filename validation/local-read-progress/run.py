#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Observe an exact mounted cold read while a different file's fsync is held."""
import argparse
import ctypes
import errno
import hashlib
import json
import mmap
import os
import secrets
import signal
from select import select
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path


PAYLOAD = hashlib.shake_256(b"unrelated committed bytes").digest(1 << 20)
UPDATE = hashlib.shake_256(b"different file").digest(1 << 20)
PREFIX = hashlib.shake_256(b"not the requested range").digest(1 << 20)
SECOND_PAYLOAD = hashlib.shake_256(b"other child committed bytes").digest(1 << 20)
SECOND_FILE = hashlib.shake_256(b"second inode on the first child").digest(1 << 20)
HOLE = bytes(len(UPDATE))
CHUNK = 128 << 10
MANIFEST_PATCH = UPDATE[:CHUNK // 4]
EOF_TAILS = {"eof": CHUNK // 2, "tiny-eof": CHUNK // 4}
OVERWRITE_ADMISSION = {
    "overwrite-admission": MANIFEST_PATCH,
    "overwrite-small": MANIFEST_PATCH[:2048],
    "overwrite-buffered": MANIFEST_PATCH,
    "overwrite-buffered-small": MANIFEST_PATCH[:2048],
    "overwrite-eof": MANIFEST_PATCH,
    "overwrite-eof-gap": MANIFEST_PATCH,
}
BUFFERED_OVERWRITE = ("overwrite-buffered", "overwrite-buffered-small")
# Both second writes overlap this range and also reach committed bytes.
FIRST_OVERWRITE = SECOND_FILE[:4096 + 1024]
APPEND_ADMISSION = {
    "append-admission": MANIFEST_PATCH,
    "append-unaligned": MANIFEST_PATCH,
    "append-unaligned-small": MANIFEST_PATCH[:2048],
    "append-enospc": MANIFEST_PATCH,
    "append-buffered": MANIFEST_PATCH,
    "append-buffered-small": MANIFEST_PATCH[:2048],
}
BUFFERED_APPEND = ("append-buffered", "append-buffered-small")
FIRST_APPEND = PREFIX[:4096]
BUFFERED_SHRINK = {"shrink-aligned": 2 * CHUNK, "shrink-partial": 2 * CHUNK + 4096}
SHRINK_TAIL = ("shrink-tail", "shrink-tail-cold")
SHRINK_OWNER_LOSS = "shrink-cold-owner-loss"
SHRINK_COLD_BATCH = ("shrink-cold-batch", "shrink-cold-removed", SHRINK_OWNER_LOSS)
SHRINK = {**BUFFERED_SHRINK, "shrink-clean": 2 * CHUNK + 4096,
          **dict.fromkeys((*SHRINK_TAIL, *SHRINK_COLD_BATCH), 2 * CHUNK + 4096)}
SHRINK_TAIL_WITNESS = b"tidefs:truncate:retained-tail"
SPARSE_START = 3 * CHUNK
SPARSE_PAYLOAD = HOLE[:SPARSE_START] + PAYLOAD[:CHUNK] + HOLE[SPARSE_START + CHUNK:]

PLACEMENT = {}
for which in ("A", "B"):
    witness = f"tidefs:ordinary:placement:file:{which}!".encode()
    PLACEMENT[f"write-{which}"] = witness + hashlib.shake_256(witness).digest(4096 - len(witness))


def punch(fd, offset, length):
    libc = ctypes.CDLL(None, use_errno=True)
    fallocate = libc.fallocate64
    fallocate.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)
    if fallocate(fd, 0x03, offset, length) != 0:  # KEEP_SIZE | PUNCH_HOLE
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def actor(kind, path, offset, keep_open, read_len, second_handle):
    if kind in ("read", "read-writable", "read-replaced", "read-second", "read-punched", "read-second-file", "read-sparse", "read-hole", *EOF_TAILS):
        expected = {"read": PAYLOAD, "read-writable": PAYLOAD, "read-replaced": UPDATE, "read-second": SECOND_PAYLOAD,
                    "read-punched": HOLE, "read-second-file": SECOND_FILE,
                    "read-sparse": SPARSE_PAYLOAD, "read-hole": HOLE,
                    **{name: PAYLOAD[:length] for name, length in EOF_TAILS.items()}}[kind][:read_len]
        flags = (os.O_RDWR if kind == "read-writable" else os.O_RDONLY) | os.O_DIRECT
        first = os.open(path, flags) if second_handle else None
        fd = os.open(path, flags)
        if second_handle == "close-first":
            os.close(first)
            first = None
        with mmap.mmap(-1, read_len) as buf:
            print("open", flush=True)
            command = sys.stdin.buffer.read(1)
            if command in (b"s", b"d"):
                (os.fsync if command == b"s" else os.fdatasync)(fd)
                print("synced", flush=True)
                command = sys.stdin.buffer.read(1)
            assert command == b"g"
            assert os.preadv(fd, [buf], offset) == len(expected)
            assert buf[:len(expected)] == expected
            print("verified", flush=True)
            if keep_open:
                assert sys.stdin.buffer.read(1) == b"x"
        os.close(fd)
        if first is not None:
            os.close(first)
    elif kind == SHRINK_OWNER_LOSS:
        disconnect = (errno.ECONNABORTED, errno.ENOTCONN, errno.EIO)
        fd = os.open(path, os.O_RDWR)
        interrupted = False
        try:
            print("open", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            try:
                os.ftruncate(fd, offset + SHRINK[kind])
            except OSError as error:
                if error.errno not in disconnect:
                    raise
                interrupted = True
            else:
                raise AssertionError("truncate replied successfully after its owner was killed")
        finally:
            try:
                os.close(fd)
            except OSError as error:
                if not interrupted or error.errno not in disconnect:
                    raise
        print("interrupted", flush=True)
    elif kind == "manifest-writer-export":
        fd = os.open(path, os.O_RDWR)
        try:
            print("open", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            assert os.pwrite(fd, MANIFEST_PATCH, CHUNK + CHUNK // 4) == len(MANIFEST_PATCH)
            print("staged", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            try:
                os.fsync(fd)
            except OSError as error:
                assert error.errno == errno.EIO, error
            else:
                raise AssertionError("fsync acknowledged without status")
            print("EIO", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
        finally:
            try:
                os.close(fd)
            except OSError as error:
                print(f"closed {errno.errorcode[error.errno]}", flush=True)
            else:
                print("closed OK", flush=True)
    elif kind == "manifest-writer-owner-loss":
        fd = os.open(path, os.O_RDWR)
        disconnected = (errno.ECONNABORTED, errno.ENOTCONN, errno.EIO)
        try:
            print("open", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            start = CHUNK + CHUNK // 4
            assert os.pwrite(fd, MANIFEST_PATCH, start) == len(MANIFEST_PATCH)
            print("staged", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            try:
                os.fsync(fd)
            except OSError as error:
                assert error.errno in disconnected, error
            else:
                raise AssertionError("fsync acknowledged after owner loss")
        finally:
            try:
                os.close(fd)
            except OSError as error:
                assert error.errno in disconnected, error
        print("disconnected", flush=True)
    elif kind == "queue-cap-sync":
        fd = os.open(path, os.O_RDONLY)
        try:
            print("open", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            try:
                os.fsync(fd)
            except OSError as error:
                assert error.errno == errno.EBUSY, error
                print("EBUSY", flush=True)
                assert sys.stdin.buffer.read(1) == b"g"
                os.fsync(fd)
            print("verified", flush=True)
        finally:
            os.close(fd)
    elif kind == "dirty-close":
        fd = os.open(path, os.O_RDWR)
        try:
            print("open", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            start = CHUNK + CHUNK // 4
            assert os.pwrite(fd, MANIFEST_PATCH, start) == len(MANIFEST_PATCH)
            print("dirty", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
        finally:
            os.close(fd)
        print("closed", flush=True)
    elif kind == "dirsync":
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        try:
            print("open", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            os.fsync(fd)
            print("verified", flush=True)
        finally:
            os.close(fd)
    else:
        with open(path, "ab" if kind == "append" or kind in APPEND_ADMISSION else "r+b", buffering=0) as f:
            print("open", flush=True)
            if kind in BUFFERED_APPEND:
                assert sys.stdin.buffer.read(1) == b"g"
                assert f.write(FIRST_APPEND) == len(FIRST_APPEND)
                print("staged", flush=True)
            elif kind in BUFFERED_OVERWRITE:
                assert sys.stdin.buffer.read(1) == b"g"
                assert os.pwrite(f.fileno(), FIRST_OVERWRITE, offset - 4096) == len(FIRST_OVERWRITE)
                print("staged", flush=True)
            elif kind in BUFFERED_SHRINK:
                assert sys.stdin.buffer.read(1) == b"g"
                assert os.pwrite(f.fileno(), UPDATE[:CHUNK], offset) == CHUNK
                print("staged", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            if kind in SHRINK:
                os.ftruncate(f.fileno(), offset + SHRINK[kind])
                print("truncated", flush=True)
                os.fsync(f.fileno())
                print("verified", flush=True)
                return
            if kind == "append":
                f.seek(0)
            if kind == "punch-writer":
                punch(f.fileno(), offset, len(HOLE))
                print("punched", flush=True)
            elif kind in ("manifest-writer", "manifest-writer-eio", "manifest-writer-eagain"):
                assert os.pwrite(f.fileno(), MANIFEST_PATCH, CHUNK + CHUNK // 4) == len(MANIFEST_PATCH)
                print("staged", flush=True)
                assert sys.stdin.buffer.read(1) == b"g"
            elif kind in OVERWRITE_ADMISSION:
                payload = OVERWRITE_ADMISSION[kind]
                assert os.pwrite(f.fileno(), payload, offset) == len(payload)
                print("written", flush=True)
            elif kind in APPEND_ADMISSION:
                f.seek(0)
                payload = APPEND_ADMISSION[kind]
                if kind == "append-enospc":
                    before = os.fstat(f.fileno()).st_size
                    try:
                        f.write(payload)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC, error
                    else:
                        raise AssertionError("append did not refuse at admission")
                    assert os.fstat(f.fileno()).st_size == before
                    print("ENOSPC", flush=True)
                    return
                assert f.write(payload) == len(payload)
                print("written", flush=True)
            elif kind == "pressure-writer":
                written = 0
                for stride in (len(UPDATE), 4096):
                    while written < 64 << 20:
                        start = written % len(UPDATE)
                        try:
                            count = f.write(UPDATE[start:start + stride])
                        except OSError as error:
                            assert error.errno == errno.ENOSPC, error
                            break
                        assert count == stride
                        written += count
                    else:
                        raise AssertionError("disposable Pool did not fill")
                # The last write was refused even at 4 KiB. Keep the handle
                # open and wait: the append must refuse before we sync it.
                assert os.fstat(f.fileno()).st_size == written
                print(f"funded {written}", flush=True)
                assert sys.stdin.buffer.read(1) == b"g"
            else:
                payload = PLACEMENT.get(kind, UPDATE)
                if kind in PLACEMENT:
                    print("issuing", flush=True)
                assert f.write(payload) == len(payload)
                if kind in PLACEMENT:
                    print("written", flush=True)
            if kind in ("manifest-writer-eio", "manifest-writer-eagain"):
                expected = errno.EIO if kind == "manifest-writer-eio" else errno.EAGAIN
                try:
                    os.fsync(f.fileno())
                except OSError as error:
                    assert error.errno == expected, error
                else:
                    raise AssertionError("fsync succeeded instead of returning the expected error")
                print(errno.errorcode[expected], flush=True)
                assert sys.stdin.buffer.read(1) == b"g"
            os.fsync(f.fileno())
            print("verified", flush=True)


def scenario(cli, work, mode, require_overlap, read_first, replace_child, active_worker_limit,
             offset, status_mode, sibling_writer, observe_capacity, second_child, append_writer,
             directory_sync, file_sync, expect_wait, catalog_mode, punch_mode, second_file, placement, sparse,
             short_read, second_handle, primary_reader, writer_manifest, reader_manifest, overwrite_admission, manifest_provider, manifest_error, manifest_close, manifest_death, manifest_owner_loss):
    clean_env = dict(os.environ)
    if overwrite_admission in ("overwrite-eof", "overwrite-eof-gap"):
        # Leave committed bytes on both sides of the last chunk boundary.
        offset += CHUNK // 2
    if overwrite_admission in SHRINK_COLD_BATCH:
        # Seven materialized rows, with a nonzero cut and one removed row.
        offset = 3 * CHUNK
    pressure = overwrite_admission == "append-enospc"
    clean_env.pop("LD_PRELOAD", None)
    clean_env.pop("TIDEFS_EXPERIMENT_HOST_MANIFEST_READ", None)
    clean_env.pop("TIDEFS_CONTENT_CHUNK_SIZE", None)
    env = dict(clean_env, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)
    row = Path(tempfile.mkdtemp(prefix="local-read-progress-", dir=work))
    mnt = row / "mnt"
    mnt.mkdir()
    name = "qaprog" + secrets.token_hex(4)
    member = row / "member"
    with member.open("xb") as f:
        f.truncate((64 if pressure else 256) << 20)
    arm, ready, release = (row / key for key in ("arm", "ready", "release"))
    placed_b = row / "placed-b"
    os.mkfifo(release, 0o600)
    dual_cut = read_first and second_child
    manifest_blocker = writer_manifest and mode == "child"
    hold_sync = dual_cut or manifest_blocker
    sync_arm, sync_ready, sync_release = (row / key for key in ("sync-arm", "sync-ready", "sync-release"))
    if hold_sync:
        os.mkfifo(sync_release, 0o600)
    interposer = row / "stall.so"
    sp.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
            "-o", interposer, Path(__file__).with_name("stall.c"), "-ldl"],
           check=True, timeout=30, env=clean_env)
    owner = writer = reader = other_reader = file_reader = blocker = provider = closer = None
    abort_fd = None
    stuck_close = False
    pending_status = []

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

    def ok(*args):
        result = ctl(*args)
        assert result.returncode == 0, (args, result.stderr, result.stdout)

    def mount(phase, child_env, read_only=False):
        with (row / f"{phase}.log").open("xb") as log:
            limit = [] if active_worker_limit is None else ["--active-worker-limit", str(active_worker_limit)]
            process = sp.Popen([cli, "pool", "import", name, "--foreground",
                                  "--mountpoint", mnt, *limit, *(["--read-only"] if read_only else []),
                                  "--devices", member],
                               stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, env=child_env)
        return process

    def wait_ready(process):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and process.poll() is None:
            if os.path.ismount(mnt) and ctl("pool", "status", name).returncode == 0:
                return
            time.sleep(.025)
        raise AssertionError(f"owner did not mount: {row}")

    def worker_threads(prefix):
        names = []
        for path in Path(f"/proc/{owner.pid}/task").glob("*/comm"):
            try:
                name = path.read_text().strip()
            except FileNotFoundError:
                continue
            if name.startswith(prefix):
                names.append(name)
        return sorted(names)

    def start(kind, path, keep_open=False):
        return sp.Popen([sys.executable, __file__, "actor", kind, path, str(offset), str(int(keep_open)),
                         str(CHUNK if short_read else len(PAYLOAD)), second_handle or ""], env=clean_env,
                        stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0 if placement else -1)

    read_dir = mnt if mode == "same" or primary_reader else mnt / "child"
    write_dir = mnt / "sibling" if sibling_writer else mnt
    other_dir = mnt / "other" if second_child or manifest_blocker else mnt
    blocker_path = other_dir / "blocker"
    writer_path = write_dir / "writer"
    second_path = read_dir / "readable"
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    sync_gate = os.open(sync_release, os.O_RDWR | os.O_NONBLOCK) if hold_sync else None

    def unmount_remaining():
        child_points = dict.fromkeys(p for p in (other_dir, read_dir, write_dir) if p != mnt)
        for point in (*child_points, mnt):
            if sp.run(["findmnt", "-rn", "-M", point], stdout=sp.DEVNULL, timeout=6).returncode == 0:
                sp.run(["umount", point], check=True, timeout=10)

    try:
        ok("pool", "create", name, "--file-devices", "--no-mount", "--devices", member)
        owner = mount("initial", env)
        wait_ready(owner)
        if mode == "child" and not primary_reader:
            ok("dataset", "create", "filesystem", name + "/child")
            assert os.path.ismount(read_dir)
        if sibling_writer:
            ok("dataset", "create", "filesystem", name + "/sibling")
            assert os.path.ismount(write_dir)
        window = (PAYLOAD[:EOF_TAILS[short_read]] if short_read in EOF_TAILS
                  else {"one": SPARSE_PAYLOAD, "empty": HOLE}.get(sparse, PAYLOAD))
        prefix = PREFIX[:offset] + PREFIX[:max(0, offset - len(PREFIX))]
        readable = prefix + window
        if overwrite_admission in SHRINK_COLD_BATCH:
            readable = readable[:7 * CHUNK]
        if overwrite_admission in (*SHRINK_TAIL, *SHRINK_COLD_BATCH):
            tail_start = offset + 2 * CHUNK
            if overwrite_admission in ("shrink-cold-removed", SHRINK_OWNER_LOSS):
                tail_start += CHUNK
            readable = readable[:tail_start] + SHRINK_TAIL_WITNESS + readable[tail_start + len(SHRINK_TAIL_WITNESS):]
        if overwrite_admission == "overwrite-eof":
            readable = readable[:offset + 4096]
        elif overwrite_admission == "overwrite-eof-gap":
            readable = readable[:offset - 4096]
        if overwrite_admission in ("append-unaligned", "append-unaligned-small", "append-enospc"):
            readable += PREFIX[:4096]
        old_writer = PREFIX + UPDATE + PAYLOAD if punch_mode == "writer" else b"old"
        if placement:
            readable = old_writer = bytes(4096)
        if writer_manifest:
            old_writer = PREFIX[:3 * CHUNK]
        files = [(read_dir / "readable", readable),
                 (writer_path, old_writer if active_worker_limit is None else b"")]
        if second_child or manifest_blocker:
            ok("dataset", "create", "filesystem", name + "/other")
            assert os.path.ismount(other_dir)
            files.append((blocker_path, b"old") if manifest_blocker
                         else (other_dir / "readable", PREFIX + SECOND_PAYLOAD))
        if second_file:
            files.append((read_dir / "second-file", PREFIX + SECOND_FILE))
        closer_path = mnt / "closer"
        old_closer = SECOND_FILE[:3 * CHUNK]
        if manifest_close:
            files.append((closer_path, old_closer))
        for path, data in files:
            with path.open("xb") as f:
                if sparse and path == read_dir / "readable":
                    f.write(PREFIX)
                    if sparse == "one":
                        f.seek(offset + SPARSE_START)
                        f.write(PAYLOAD[:CHUNK])
                    f.truncate(len(readable))
                else:
                    f.write(data)
                f.flush()
                os.fsync(f.fileno())
        for directory in set((read_dir, write_dir, other_dir, mnt)):
            fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
            os.fsync(fd)
            os.close(fd)
        ok("pool", "export", name)
        assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
        child_env = dict(env, LD_PRELOAD=str(interposer), TIDEFS_TEST_STALL_MEMBER=str(member),
                         TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(ready),
                         TIDEFS_TEST_STALL_RELEASE=str(release))
        if placement:
            child_env["TIDEFS_TEST_PLACED_B"] = str(placed_b)
        if overwrite_admission in (*SHRINK_TAIL, *SHRINK_COLD_BATCH):
            child_env["TIDEFS_TEST_STALL_MANIFEST"] = "shrink-tail"
        elif reader_manifest or overwrite_admission:
            child_env["TIDEFS_TEST_STALL_MANIFEST"] = "first"
        elif read_first:
            child_env["TIDEFS_TEST_STALL_READ"] = "1"
        if writer_manifest:
            child_env["TIDEFS_TEST_STALL_MANIFEST"] = writer_manifest
        if hold_sync:
            child_env.update(TIDEFS_TEST_SYNC_ARM=str(sync_arm), TIDEFS_TEST_SYNC_READY=str(sync_ready),
                             TIDEFS_TEST_SYNC_RELEASE=str(sync_release))
        if manifest_provider:
            sockets = row / "io"
            sockets.mkdir(mode=0o700)
            provider_env = child_env

            def start_provider(phase):
                with (row / f"provider-{phase}.log").open("xb") as log:
                    process = sp.Popen([manifest_provider, sockets, "1"], env=provider_env,
                                       stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
                deadline = time.monotonic() + 5
                while not (sockets / "manifest-read").is_socket() and process.poll() is None:
                    if time.monotonic() >= deadline:
                        process.kill()
                        process.wait(timeout=5)
                        raise AssertionError("provider socket absent")
                    time.sleep(.025)
                assert process.poll() is None, (row / f"provider-{phase}.log").read_text()
                return process

            provider = start_provider("initial")
            child_env = dict(env, TIDEFS_EXPERIMENT_HOST_MANIFEST_READ=str(sockets))
        owner = mount("cold", child_env)
        wait_ready(owner)
        if manifest_close or manifest_owner_loss:
            # Open the exact connection before starting clients so a failed row can be reaped.
            assert os.readlink("/proc/self/ns/mnt") != os.readlink("/proc/1/ns/mnt")
            device = mnt.stat().st_dev
            assert device != row.stat().st_dev and os.major(device) == 0
            abort_fd = os.open(f"/sys/fs/fuse/connections/{os.minor(device)}/abort", os.O_WRONLY)
        if manifest_close:
            closer = start("dirty-close", closer_path)
            assert select([closer.stdout], [], [], 5)[0] and closer.stdout.readline() == b"open\n"
            closer.stdin.write(b"g")
            closer.stdin.flush()
            assert select([closer.stdout], [], [], 5)[0] and closer.stdout.readline() == b"dirty\n"
        if active_worker_limit is not None:
            rejected = ctl("pool", "import", name, "--foreground", "--mountpoint", mnt,
                           "--active-worker-limit", "4", "--devices", member)
            assert rejected.returncode != 0 and "another owner holds the Pool" in rejected.stderr, rejected
            assert not worker_threads(("tidefs-read-", "tidefs-write-", "tidefs-csum-"))
        # Open handles in advance so only READ, not LOOKUP or OPEN, is probed.
        if placement:
            writer = start("write-A", writer_path)
        elif writer_manifest:
            writer_kind = ("manifest-writer-owner-loss" if manifest_owner_loss else
                           "manifest-writer-eio" if manifest_error or manifest_death else "manifest-writer")
            writer = start(writer_kind, writer_path)
            if manifest_blocker:
                blocker = start("write", blocker_path)
                assert select([blocker.stdout], [], [], 5)[0]
                assert blocker.stdout.readline() == b"open\n"
        elif directory_sync == "dirty":
            (write_dir / "pending").mkdir()
            writer = start("dirsync", write_dir)
        elif punch_mode == "writer":
            writer = start("punch-writer", writer_path)
        elif pressure:
            writer = start("pressure-writer", writer_path)
        else:
            writer = start("append" if append_writer else "write", writer_path)
        read_kind = ("read-punched" if punch_mode == "reader" else "read-replaced" if replace_child
                     else "read-writable" if reader_manifest or (primary_reader and read_first)
                     else short_read if short_read in EOF_TAILS
                     else {"one": "read-sparse", "empty": "read-hole"}.get(sparse, "read"))
        reader = start(overwrite_admission or ("write-B" if placement else read_kind), second_path,
                       keep_open=bool(second_file))
        for process in (writer, reader):
            assert select([process.stdout], [], [], 5)[0]
            assert process.stdout.readline() == b"open\n"
        if second_file:
            file_reader = start("read-second-file", read_dir / "second-file", keep_open=True)
            assert select([file_reader.stdout], [], [], 5)[0]
            assert file_reader.stdout.readline() == b"open\n"
        if second_child:
            other_reader = start("read-second", other_dir / "readable")
            assert select([other_reader.stdout], [], [], 5)[0]
            assert other_reader.stdout.readline() == b"open\n"
        if directory_sync == "clean":
            fd = os.open(read_dir, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
        if file_sync:
            reader.stdin.write(b"s" if file_sync == "fsync" else b"d")
            reader.stdin.flush()
            assert select([reader.stdout], [], [], 5)[0]
            assert reader.stdout.readline() == b"synced\n"
        if observe_capacity == "pool-status":
            result = ctl("pool", "status", name, "--json")
            assert result.returncode == 0, (result.stderr, result.stdout)
            status = json.loads(result.stdout)
            assert status["physical_capacity"]["total_bytes"] > 0, status
            assert status["carrier_statfs"]["total_blocks"] > 0, status
        elif observe_capacity == "statvfs":
            assert os.statvfs(read_dir).f_blocks > 0
        if punch_mode == "reader":
            # Keep the original child handle open. Its old admission cannot
            # return the pre-punch bytes during the later root barrier.
            with (read_dir / "readable").open("r+b", buffering=0) as f:
                punch(f.fileno(), offset, len(HOLE))
                os.fsync(f.fileno())
        if replace_child:
            # Keep the original read handle open. The old plan must not
            # return old bytes once another handle rewrites the inode.
            with (read_dir / "readable").open("r+b", buffering=0) as f:
                f.seek(offset)
                assert f.write(UPDATE) == len(UPDATE)
                os.fsync(f.fileno())
        if writer_manifest:
            writer.stdin.write(b"g")
            writer.stdin.flush()
            assert select([writer.stdout], [], [], 5)[0] and writer.stdout.readline() == b"staged\n"
        if overwrite_admission == "shrink-tail":
            # Populate the exact allocation cache through a real write and
            # sync, without replacing the selected tail chunk.
            with second_path.open("r+b", buffering=0) as f:
                assert os.pwrite(f.fileno(), UPDATE[:CHUNK], offset) == CHUNK
                os.fsync(f.fileno())
            readable = readable[:offset] + UPDATE[:CHUNK] + readable[offset + CHUNK:]
        if overwrite_admission in (*BUFFERED_APPEND, *BUFFERED_OVERWRITE, *BUFFERED_SHRINK):
            reader.stdin.write(b"g")
            reader.stdin.flush()
            assert select([reader.stdout], [], [], 5)[0] and reader.stdout.readline() == b"staged\n"
        first, second = (reader, writer) if read_first else (writer, reader)
        arm.touch(exist_ok=False)
        first.stdin.write(b"g")
        first.stdin.flush()
        deadline = time.monotonic() + 8
        while not ready.exists() and time.monotonic() < deadline and first.poll() is None:
            time.sleep(.01)
        assert ready.exists() and first.poll() is None, "no held member operation"
        if blocker:
            # With an idle owner, raw pin refusal can read via the guarded
            # path. Hold another mount's sync to distinguish it.
            sync_arm.touch(exist_ok=False)
            blocker.stdin.write(b"g")
            blocker.stdin.flush()
            deadline = time.monotonic() + 5
            while not sync_ready.exists() and time.monotonic() < deadline and blocker.poll() is None:
                time.sleep(.01)
            assert sync_ready.exists(), "unrelated writer did not reach its member barrier"
        if placement:
            assert select([writer.stdout], [], [], 1)[0] and writer.stdout.readline() == b"issuing\n"
        if punch_mode == "writer":
            assert not select([writer.stdout], [], [], 0)[0], "hole punch replied before its barrier"
        if status_mode or catalog_mode:
            query = ["dataset", "list", "--pool", name] if catalog_mode else ["pool", "status", name]
            expected = catalog_mode or status_mode
            for arguments in ([], ["--json"]):
                process = sp.Popen([cli, *query, *arguments], env=env,
                                   stdout=sp.PIPE, stderr=sp.PIPE, text=True)
                pending_status.append(process)
                try:
                    stdout, stderr = process.communicate(timeout=1.5)
                except sp.TimeoutExpired:
                    assert expected == "blocked", "live query waited behind the barrier"
                else:
                    if expected == "ready":
                        assert process.returncode == 0 and not stderr, (stdout, stderr)
                        if arguments:
                            reply = json.loads(stdout)
                            assert reply["ok"] and reply["pool"] == name, reply
                            rows = {item["name"]: item for item in reply["items"]}
                            for dataset, mountpoint in ((name, mnt), (name + "/child", read_dir)):
                                item = rows[dataset]
                                assert item["mountpoint"] == str(mountpoint), item
                                assert item["type"] == "filesystem" and item["used"] is None and item["available"] is None, item
                        else:
                            rows = {line.split()[0]: line.split()[1:] for line in stdout.splitlines()}
                            assert rows[name] == ["filesystem", "-", "-", str(mnt)], rows
                            assert rows[name + "/child"] == ["filesystem", "-", "-", str(read_dir)], rows
                        pending_status.remove(process)
                        continue
                    assert expected == "busy" and process.returncode == 1, (stdout, stderr)
                    if arguments:
                        reply = json.loads(stdout)
                        assert reply["kind"] == "owner_busy" and reply["retryable"] is True, reply
                        if catalog_mode:
                            assert (reply["command"], reply["operation"]) == ("dataset", "list"), reply
                            assert reply["owner_required"] and "items" not in reply, reply
                        else:
                            assert reply["owner_response"] == "refused" and reply["status_facts_accepted"] is False, reply
                            assert not ({"physical_capacity", "carrier_statfs", "members"} & reply.keys()), reply
                    else:
                        operation = "dataset list" if catalog_mode else "pool status"
                        assert not stdout and f"retry {operation}" in stderr, (stdout, stderr)
                    pending_status.remove(process)
        if dual_cut:
            sync_arm.touch(exist_ok=False)
        # A guarded read can occupy the child session's request loop. In
        # the rewrite control, test the untouched inode before issuing it.
        def probe_second_file():
            file_reader.stdin.write(b"g")
            file_reader.stdin.flush()
            if not select([file_reader.stdout], [], [], 1.5)[0]:
                return False
            assert file_reader.stdout.readline() == b"verified\n"
            return True

        if file_reader and replace_child:
            file_completed = probe_second_file()
        second.stdin.write(b"g")
        second.stdin.flush()
        if placement:
            assert select([second.stdout], [], [], 2)[0] and second.stdout.readline() == b"issuing\n"
            replied = False
            synced = False
            deadline = time.monotonic() + 1.5
            while time.monotonic() < deadline:
                if select([second.stdout], [], [], .01)[0]:
                    event = second.stdout.readline()
                    if event == b"written\n":
                        replied = True
                    elif event == b"verified\n":
                        synced = True
                        break
                    else:
                        raise AssertionError(f"write B failed: {event!r}")
            placed = placed_b.exists()
            assert placed == (placement == "overlap"), "unexpected member placement while A held"
            assert not synced or placed, "B acknowledged sync before its member write"
            print(f"{mode}: B write reply={replied} member write={placed} fsync reply={synced}", flush=True)
            completed = synced
        elif dual_cut:
            deadline = time.monotonic() + 5
            while not sync_ready.exists() and time.monotonic() < deadline and writer.poll() is None:
                time.sleep(.01)
            assert sync_ready.exists(), "writer did not reach its member barrier with the reader held"
            completed = False
        elif pressure:
            assert select([writer.stdout], [], [], 10)[0], "root could not use space during manifest read"
            event = writer.stdout.readline().split()
            assert len(event) == 2 and event[0] == b"funded", event
            funded = int(event[1])
            assert funded > 0
            completed = True
        else:
            completed = bool(select([second.stdout], [], [], 1.5)[0])
        if completed and not pressure:
            assert second.stdout.readline() == b"verified\n"
        if file_reader and not replace_child:
            file_completed = probe_second_file()
        if other_reader:
            other_reader.stdin.write(b"g")
            other_reader.stdin.flush()
            other_completed = bool(select([other_reader.stdout], [], [], 1.5)[0])
            if other_completed:
                assert other_reader.stdout.readline() == b"verified\n"
        if active_worker_limit is not None:
            expected = 0 if active_worker_limit == 0 else 2
            assert len(worker_threads("tidefs-read-")) == expected
            assert not worker_threads(("tidefs-write-", "tidefs-csum-"))
        assert first.poll() is None, "held operation returned before release"
        if overwrite_admission:
            assert not select([reader.stdout], [], [], 0)[0], "held file operation replied before release"
        if overwrite_admission == SHRINK_OWNER_LOSS:
            assert completed and writer.wait(timeout=10) == 0, "unrelated fsync did not complete before owner loss"
            # Fail only the owner started by this fixture. Never release the
            # read gate: this truncate must not reach mutation or reply.
            owner.kill()
            assert owner.wait(timeout=10) == -signal.SIGKILL
            assert reader.wait(timeout=10) == 0 and reader.stdout.read() == b"interrupted\n"
            unmount_remaining()
            owner = mount("recover-after-owner-loss", env)
            wait_ready(owner)
            assert writer_path.read_bytes() == UPDATE
            assert second_path.read_bytes() == readable
            ok("pool", "export", name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
            print(f"{'primary' if primary_reader else mode}: synced writer and exact pre-truncate file recovered after SIGKILL")
            return
        if dual_cut:
            assert not select([writer.stdout, reader.stdout], [], [], 0)[0], "a held operation replied early"
        if writer_manifest:
            held = [writer.stdout] if blocker is None else [writer.stdout, blocker.stdout]
            assert not select(held, [], [], 0)[0], "a held fsync replied early"
        if manifest_close:
            closer.stdin.write(b"g")
            closer.stdin.flush()
            stuck_close = True
            returned = bool(select([closer.stdout], [], [], 1.5)[0])
            if manifest_close == "blocked":
                assert not returned, "control closed without the preparation credit"
                os.write(gate, b"g")
                assert not select([writer.stdout, closer.stdout], [], [], 2)[0], "control drained after worker release"
                assert provider.poll() is None and owner.poll() is None
                print("control: dirty close and original fsync both stuck after provider release", flush=True)
                return
            assert returned and closer.stdout.readline() == b"closed\n", "dirty close did not finish during hold"
            assert closer.wait(timeout=5) == 0
            stuck_close = False
            assert not select([writer.stdout], [], [], 0)[0], "original fsync replied before release"
            print("candidate: dirty close returned while original fsync was held", flush=True)
        if manifest_owner_loss:
            assert completed and reader.wait(timeout=5) == 0
            owner.kill()
            assert owner.wait(timeout=5) == -signal.SIGKILL
            assert writer.wait(timeout=5) == 0 and writer.stdout.read() == b"disconnected\n"
            unmount_remaining()

            def member_digest():
                digest = hashlib.sha256()
                with member.open("rb") as media:
                    while block := media.read(1 << 20):
                        digest.update(block)
                return digest.digest()

            before = member_digest()
            refusal = ctl("pool", "import", name, "--foreground", "--no-mount", "--read-only", "--devices", member)
            assert refusal.returncode != 0 and "delegated member I/O in flight" in refusal.stderr, refusal
            assert member_digest() == before and provider.poll() is None
            os.write(gate, b"g")
            deadline = time.monotonic() + 8
            for attempt in range(20):
                owner = mount(f"takeover-{attempt}", env, read_only=True)
                until = min(deadline, time.monotonic() + 1)
                while owner.poll() is None and not os.path.ismount(mnt) and time.monotonic() < until:
                    time.sleep(.025)
                if owner.poll() is None:
                    wait_ready(owner)
                    break
                assert "delegated member I/O in flight" in (row / f"takeover-{attempt}.log").read_text()
                assert time.monotonic() < deadline
            else:
                raise AssertionError("takeover did not observe the provider drain")
            assert writer_path.read_bytes() == old_writer and second_path.read_bytes() == readable
            assert provider.poll() is None and member_digest() == before
            ok("pool", "export", name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
            print("owner death: refused takeover during worker custody; exact predecessor and guard after drain", flush=True)
            return
        if hold_sync:
            os.write(sync_gate, b"g")
        if manifest_death:
            provider.kill()
            assert provider.wait(timeout=5) == -signal.SIGKILL
        else:
            os.write(gate, b"e" if manifest_error else b"g")
        if manifest_error or manifest_death:
            assert select([writer.stdout], [], [], 5)[0] and writer.stdout.readline() == b"EIO\n"
            arm.unlink()
            if manifest_death:
                (sockets / "manifest-read").unlink()
                provider = start_provider("replacement")
            writer.stdin.write(b"g")
            writer.stdin.flush()
            fault = "worker death" if manifest_death else "host read failure"
            print(f"{fault} reached fsync as EIO; retrying on the same handle", flush=True)
        if pressure:
            assert select([reader.stdout], [], [], 10)[0], "append did not return after manifest release"
            assert reader.stdout.readline() == b"ENOSPC\n"
            assert second_path.read_bytes() == readable
            writer.stdin.write(b"g")
            writer.stdin.flush()
        if second_file:
            # Neither reader should issue RELEASE during the barrier.
            for process in (reader, file_reader):
                process.stdin.write(b"x")
                process.stdin.flush()
        assert writer.wait(timeout=15) == 0 and reader.wait(timeout=15) == 0
        if pressure:
            assert writer.stdout.read() == b"verified\n"
            print(f"append returned ENOSPC before {funded} accepted root bytes were synced")
        elif overwrite_admission in SHRINK:
            assert reader.stdout.read() == b"truncated\nverified\n"
        elif overwrite_admission:
            assert reader.stdout.read() == b"written\nverified\n"
        if blocker:
            assert blocker.wait(timeout=15) == 0 and blocker.stdout.readline() == b"verified\n"
        if punch_mode == "writer":
            assert writer.stdout.readline() == b"punched\n"
        if placement:
            assert placed_b.is_file(), "B never wrote its payload to the member"
            assert writer.stdout.read() == b"written\nverified\n"
            expected = (b"" if replied else b"written\n") + (b"" if synced else b"verified\n")
            assert second.stdout.read() == expected
        elif not completed:
            assert second.stdout.readline() == b"verified\n"
        if file_reader:
            assert file_reader.wait(timeout=15) == 0
            if not file_completed:
                assert file_reader.stdout.readline() == b"verified\n"
        if other_reader:
            assert other_reader.wait(timeout=15) == 0
            if not other_completed:
                assert other_reader.stdout.readline() == b"verified\n"
        expected_write = PLACEMENT["write-A"] if placement else b"old" + UPDATE if append_writer else UPDATE
        if writer_manifest:
            start = CHUNK + CHUNK // 4
            expected_write = old_writer[:start] + MANIFEST_PATCH + old_writer[start + len(MANIFEST_PATCH):]
        if placement:
            assert second_path.read_bytes() == PLACEMENT["write-B"]
        if directory_sync == "dirty":
            expected_write = b"old"
        if punch_mode == "writer":
            expected_write = PREFIX + HOLE + PAYLOAD
        def verify_writer():
            if not pressure:
                assert writer_path.read_bytes() == expected_write
                return
            with writer_path.open("rb") as f:
                for remaining in range(funded, 0, -len(UPDATE)):
                    length = min(remaining, len(UPDATE))
                    assert f.read(length) == UPDATE[:length]
                assert not f.read(1)

        verify_writer()
        if status_mode or catalog_mode:
            for process in pending_status:
                stdout, stderr = process.communicate(timeout=15)
                assert process.returncode == 0, (stdout, stderr)
            result = ctl(*query, "--json")
            assert result.returncode == 0, (result.stdout, result.stderr)
            reply = json.loads(result.stdout)
            if catalog_mode:
                assert reply["ok"] and reply["pool"] == name, reply
                rows = {item["name"]: item for item in reply["items"]}
                for dataset, mountpoint in ((name, mnt), (name + "/child", read_dir)):
                    item = rows[dataset]
                    assert item["type"] == "filesystem" and item["mountpoint"] == str(mountpoint), item
                    assert item["used"] > 0 and item["available"] > 0, item
            else:
                assert reply["owner_kind"] == "fuse" and reply["members_present"] == 1, reply
                assert reply["physical_capacity"]["total_bytes"] > 0 and reply["carrier_statfs"]["total_blocks"] > 0, reply
            print(f"mounted text and JSON query: {expected} during barrier, current after release")
        if active_worker_limit is not None:
            with (mnt / "second").open("xb") as f:
                f.write(UPDATE)
                f.flush()
                os.fsync(f.fileno())
            assert len(worker_threads("tidefs-write-")) == expected
            scrub = ctl("pool", "scrub", name)
            assert scrub.returncode == 0, scrub
            assert len(worker_threads("tidefs-scrub-")) == expected
        ok("pool", "export", name)
        assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
        observer = "write" if read_first else "read"
        if not (placement or pressure):
            print(f"{'primary' if primary_reader else mode}: {observer} "
                  f"{'completed during stall' if completed else 'blocked until release'}")
        if other_reader:
            print(f"second child: read {'completed during stall' if other_completed else 'blocked until release'}")
            if require_overlap:
                assert other_completed, "second child did not complete before member release"
        if require_overlap and not (replace_child or dual_cut or punch_mode == "reader"):
            assert completed, f"independent {observer} did not complete before member release"
        if file_reader:
            want_overlap = second_file == "overlap"
            assert file_completed == want_overlap, "wrong admission for the second file"
            print(f"second file: read {'completed during stall' if file_completed else 'blocked until release'}")
        if expect_wait:
            assert not completed, "baseline cold read did not wait for the barrier"
        if replace_child and (not offset or sparse or short_read or sibling_writer or other_reader or second_handle):
            assert not completed, "a rewritten reader must not use its withdrawn view"
        if directory_sync == "dirty":
            assert not completed, "a dirty directory commit must withdraw the view"
        if punch_mode == "reader":
            assert not completed, "a punched child must not use its withdrawn view"
        verify_reader = (directory_sync or file_sync or replace_child or catalog_mode or punch_mode
                         or second_file or sparse or short_read or second_handle or primary_reader or writer_manifest
                         or reader_manifest or overwrite_admission)
        if placement or append_writer or verify_reader:
            owner = mount("verify-reopen", env)
            wait_ready(owner)
            verify_writer()
            if manifest_close:
                start = CHUNK + CHUNK // 4
                assert closer_path.read_bytes() == old_closer[:start] + MANIFEST_PATCH + old_closer[start + len(MANIFEST_PATCH):]
            if blocker:
                assert blocker_path.read_bytes() == UPDATE
            if placement:
                assert second_path.read_bytes() == PLACEMENT["write-B"]
            if verify_reader:
                expected_read = readable[:offset] + UPDATE if replace_child else readable
                if overwrite_admission in APPEND_ADMISSION and not pressure:
                    if overwrite_admission in BUFFERED_APPEND:
                        expected_read += FIRST_APPEND
                    expected_read += APPEND_ADMISSION[overwrite_admission]
                elif overwrite_admission in OVERWRITE_ADMISSION:
                    if overwrite_admission in BUFFERED_OVERWRITE:
                        start = offset - 4096
                        expected_read = expected_read[:start] + FIRST_OVERWRITE + expected_read[start + len(FIRST_OVERWRITE):]
                    patch = OVERWRITE_ADMISSION[overwrite_admission]
                    untouched = expected_read[:offset].ljust(offset, b"\0")
                    expected_read = untouched + patch + expected_read[offset + len(patch):]
                if overwrite_admission in SHRINK:
                    cut = offset + SHRINK[overwrite_admission]
                    expected_read = readable[:cut]
                    if overwrite_admission in BUFFERED_SHRINK:
                        expected_read = readable[:offset] + UPDATE[:CHUNK] + readable[offset + CHUNK:cut]
                if punch_mode == "reader":
                    expected_read = readable[:offset] + HOLE
                assert (read_dir / "readable").read_bytes() == expected_read
                if overwrite_admission in SHRINK:
                    with second_path.open("r+b", buffering=0) as f:
                        f.truncate(len(readable))
                        os.fsync(f.fileno())
                    assert second_path.read_bytes() == expected_read.ljust(len(readable), b"\0")
                if sparse and not replace_child:
                    with (read_dir / "readable").open("rb") as f:
                        assert os.lseek(f.fileno(), offset, os.SEEK_HOLE) == offset
                        if sparse == "one":
                            assert os.lseek(f.fileno(), offset, os.SEEK_DATA) == offset + SPARSE_START
                            assert os.lseek(f.fileno(), offset + SPARSE_START, os.SEEK_HOLE) == offset + SPARSE_START + CHUNK
                        else:
                            assert os.lseek(f.fileno(), 0, os.SEEK_HOLE) == offset
                if punch_mode == "reader" or punch_mode == "writer":
                    hole_path = read_dir / "readable" if punch_mode == "reader" else writer_path
                    with hole_path.open("rb") as f:
                        assert os.lseek(f.fileno(), offset, os.SEEK_HOLE) == offset
                if punch_mode == "reader" or (second_file and second_child):
                    assert (other_dir / "readable").read_bytes() == PREFIX + SECOND_PAYLOAD
                if second_file:
                    assert (read_dir / "second-file").read_bytes() == PREFIX + SECOND_FILE
                if directory_sync == "dirty":
                    assert (write_dir / "pending").is_dir()
            ok("pool", "export", name)
            assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)
            print("exact state after reopen")
    finally:
        if stuck_close:
            # Stop the exact provider before aborting the verified mount, so
            # an exception cannot strand its blocking read on the fixture FIFO.
            provider.terminate()
            provider.wait(timeout=5)
            owner.kill()
            os.write(abort_fd, b"1")
        if abort_fd is not None:
            os.close(abort_fd)
        os.close(gate)
        if sync_gate is not None:
            os.close(sync_gate)
        for process in (*pending_status, file_reader, other_reader, reader, writer, closer, blocker, owner):
            if process and process.poll() is None:
                process.kill()
                process.wait(timeout=10)
        unmount_remaining()
        mnt.rmdir()
        if provider is not None and provider.poll() is None:
            provider.terminate()
            provider.wait(timeout=10)
        for path in row.iterdir():
            if manifest_provider and path == row / "io":
                (path / "manifest-read").unlink(missing_ok=True)
                path.rmdir()
            else:
                path.unlink()
        row.rmdir()


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "actor":
        actor(sys.argv[2], sys.argv[3], int(sys.argv[4]), sys.argv[5] == "1", int(sys.argv[6]), sys.argv[7])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("cli", type=Path)
        parser.add_argument("scratch", type=Path, help="existing disposable scratch directory")
        parser.add_argument("mode", choices=("same", "child"))
        parser.add_argument("--require-overlap", action="store_true")
        parser.add_argument("--read-first", action="store_true", help="stall the payload read, not the write barrier")
        parser.add_argument("--reader-manifest", action="store_true",
                            help="hold the writable reader's manifest instead of its payload")
        parser.add_argument("--overwrite-admission", choices=(*OVERWRITE_ADMISSION, *APPEND_ADMISSION, *SHRINK),
                            help="hold a write or truncate at its manifest or retained tail read")
        parser.add_argument("--writer-manifest", choices=("first", "second"),
                            help="hold file sync at the root writer's predecessor manifest; child also holds a sibling sync")
        parser.add_argument("--replace-child-before-write", action="store_true", help="rewrite the opened child inode before stalling the writer")
        parser.add_argument("--nonzero-offset", action="store_true",
                            help="read a distinct range at 1 MiB, which cannot use the plan parked at open")
        parser.add_argument("--active-worker-limit", type=int, choices=(0, 2),
                            help="verify contention and release on a write during a held child read")
        parser.add_argument("--sibling-writer", action="store_true",
                            help="use a separate attached mount for the writer")
        parser.add_argument("--status-during-barrier", choices=("blocked", "busy"),
                            help="check live status while the mounted writer still holds the member")
        parser.add_argument("--catalog-during-barrier", choices=("blocked", "busy", "ready"),
                            help="check live catalog listing while the writer still holds the member")
        parser.add_argument("--observe-capacity", choices=("pool-status", "statvfs"),
                            help="query capacity between opening the reader and arming the writer")
        parser.add_argument("--second-child", action="store_true",
                            help="read a distinct exact range on a second attached child")
        parser.add_argument("--second-file", choices=("serial", "overlap"),
                            help="check another cold inode on the first child, alongside a sibling dataset")
        parser.add_argument("--append-writer", action="store_true",
                            help="use O_APPEND and check the existing prefix and new bytes")
        parser.add_argument("--directory-sync", choices=("clean", "dirty"),
                            help="exercise a clean reader-directory fsync or hold a dirty writer-directory fsync")
        parser.add_argument("--file-sync", choices=("fsync", "fdatasync"),
                            help="sync the opened clean reader file before arming the writer")
        parser.add_argument("--punch", choices=("writer", "reader"),
                            help="punch the writer or check withdrawal of the opened reader after a punch")
        parser.add_argument("--expect-wait", action="store_true", help="require the baseline cold read to wait")
        parser.add_argument("--placement", choices=("serialized", "overlap"),
                            help="hold A before member write and check the second file's physical placement")
        geometry = parser.add_mutually_exclusive_group()
        geometry.add_argument("--sparse-single-payload", dest="sparse", action="store_const", const="one",
                              help="read one materialized chunk between holes in a cold child window")
        geometry.add_argument("--sparse-all-hole", dest="sparse", action="store_const", const="empty",
                              help="read a cold child window containing only holes")
        parser.add_argument("--short-read", choices=("aligned", "crossing", *EOF_TAILS),
                            help="read one chunk's worth at a nonzero offset")
        parser.add_argument("--second-handle", choices=("keep-first", "close-first"),
                            help="read through a second direct handle on the same inode")
        parser.add_argument("--primary-reader", action="store_true",
                            help="read the primary mount while an attached sibling writes")
        parser.add_argument("--manifest-provider", type=Path,
                            help="use a separately instrumented host worker for the same-mount manifest hold")
        parser.add_argument("--manifest-error", action="store_true", help="fail the held provider read and retry fsync")
        parser.add_argument("--manifest-close", choices=("overlap", "blocked"),
                            help="close a different dirty file while hosted fsync waits for its manifest")
        parser.add_argument("--manifest-death", action="store_true", help="kill the held host worker process and retry fsync")
        parser.add_argument("--manifest-owner-loss", action="store_true", help="kill the Pool owner while the worker holds its member")
        args = parser.parse_args()
        if args.manifest_owner_loss and (not args.manifest_provider or args.manifest_death or args.manifest_error or args.manifest_close):
            parser.error("--manifest-owner-loss requires --manifest-provider without other manifest faults")
        if args.manifest_death and (not args.manifest_provider or args.manifest_error or args.manifest_close):
            parser.error("--manifest-death requires --manifest-provider without other manifest faults")
        if args.manifest_close and (not args.manifest_provider or args.manifest_error):
            parser.error("--manifest-close requires --manifest-provider without --manifest-error")
        if args.manifest_error and not args.manifest_provider:
            parser.error("--manifest-error requires --manifest-provider")
        if args.manifest_provider and (args.mode != "same" or args.writer_manifest != "first"
                                      or not args.require_overlap):
            parser.error("--manifest-provider requires same --writer-manifest first --require-overlap")
        if args.overwrite_admission == "append-enospc" and (args.primary_reader or not args.require_overlap):
            parser.error("append-enospc requires an attached append with --require-overlap")
        if args.overwrite_admission == SHRINK_OWNER_LOSS and not args.require_overlap:
            parser.error("shrink-cold-owner-loss requires --require-overlap")
        if args.overwrite_admission and (
            args.mode != "child" or not args.nonzero_offset or not args.read_first
            or not (args.require_overlap or args.expect_wait) or args.primary_reader != args.sibling_writer
            or any((args.reader_manifest, args.writer_manifest, args.replace_child_before_write,
                    args.active_worker_limit is not None, args.status_during_barrier,
                    args.catalog_during_barrier, args.observe_capacity, args.second_child, args.second_file,
                    args.append_writer, args.directory_sync, args.file_sync, args.punch, args.placement,
                    args.sparse, args.short_read, args.second_handle))
        ):
            parser.error("--overwrite-admission requires child --nonzero-offset --read-first with one overlap verdict")
        if args.reader_manifest and (args.mode != "child" or not args.nonzero_offset or not args.read_first
                                     or args.second_child or args.sparse or args.active_worker_limit is not None):
            parser.error("--reader-manifest requires a single nonzero-offset child or primary read, read first")
        if args.writer_manifest and ((args.mode == "child") != args.nonzero_offset
                                     or not (args.require_overlap or args.expect_wait) or any((
                args.read_first, args.replace_child_before_write, args.active_worker_limit is not None,
                args.sibling_writer, args.status_during_barrier, args.catalog_during_barrier, args.observe_capacity,
                args.second_child, args.second_file, args.append_writer, args.directory_sync, args.file_sync,
                args.punch, args.placement, args.sparse, args.short_read, args.second_handle, args.primary_reader))):
            parser.error("--writer-manifest requires same or child --nonzero-offset, with an overlap verdict")
        if args.placement and any((args.require_overlap, args.read_first, args.replace_child_before_write,
                                  args.nonzero_offset, args.active_worker_limit is not None, args.sibling_writer,
                                  args.status_during_barrier, args.catalog_during_barrier, args.observe_capacity,
                                  args.second_child, args.second_file, args.append_writer, args.directory_sync,
                                  args.file_sync, args.punch, args.expect_wait, args.sparse, args.short_read,
                                  args.second_handle, args.primary_reader)):
            parser.error("--placement takes no other scenario options")
        if args.active_worker_limit is not None and (args.mode != "child" or not args.read_first):
            parser.error("--active-worker-limit requires child --read-first")
        if (args.nonzero_offset or args.sibling_writer) and args.mode != "child":
            parser.error("--nonzero-offset and --sibling-writer require child")
        if args.status_during_barrier and (args.mode != "same" or args.read_first):
            parser.error("--status-during-barrier requires same write-first")
        if args.catalog_during_barrier and (args.mode != "child" or not args.nonzero_offset or args.read_first):
            parser.error("--catalog-during-barrier requires child write-first --nonzero-offset")
        if args.observe_capacity and (args.mode != "child" or args.read_first or args.replace_child_before_write):
            parser.error("--observe-capacity requires child write-first without --replace-child-before-write")
        if args.second_child and (args.mode != "child" or not args.nonzero_offset or args.active_worker_limit is not None):
            parser.error("--second-child requires child --nonzero-offset without --active-worker-limit")
        if args.second_file:
            if args.primary_reader:
                if args.read_first or args.append_writer or args.directory_sync or args.file_sync or args.punch or args.sparse or args.short_read or args.second_handle:
                    parser.error("--second-file with --primary-reader requires ordinary file reads and a sibling overwrite")
            elif (not args.second_child or not args.require_overlap or args.read_first
                  or args.directory_sync or args.punch or args.sibling_writer):
                parser.error("--second-file requires --primary-reader or ordinary write-first --second-child --require-overlap")
        if args.append_writer and (args.mode != "child" or args.read_first):
            parser.error("--append-writer requires child write-first")
        if args.directory_sync and (args.mode != "child" or not args.nonzero_offset or args.read_first
                                    or args.replace_child_before_write or args.append_writer
                                    or args.second_child or args.observe_capacity
                                    or (args.directory_sync == "dirty" and args.require_overlap)):
            parser.error("--directory-sync requires the ordinary child --nonzero-offset row")
        if args.file_sync and (args.mode != "child" or not args.nonzero_offset or args.read_first
                               or args.directory_sync or args.observe_capacity or args.append_writer
                               or args.second_child or args.replace_child_before_write):
            parser.error("--file-sync requires the ordinary child --nonzero-offset row")
        if args.punch and (args.mode != "child" or not args.nonzero_offset or args.read_first
                           or args.directory_sync or args.file_sync or args.observe_capacity
                           or args.catalog_during_barrier or args.append_writer or args.replace_child_before_write
                           or (args.punch == "writer" and (not args.sibling_writer or args.second_child))
                           or (args.punch == "reader" and (not args.second_child or args.sibling_writer))):
            parser.error("--punch requires a nonzero-offset child: writer with --sibling-writer, reader with --second-child")
        if args.sparse and (args.mode != "child" or not args.nonzero_offset or args.punch
                            or args.active_worker_limit is not None or (args.sparse == "empty" and args.read_first)):
            parser.error("sparse windows require child --nonzero-offset; omit --punch, --active-worker-limit, and --read-first for all holes")
        if args.short_read and (args.mode != "child" or not args.nonzero_offset or args.sparse
                                 or args.punch or args.second_child or args.active_worker_limit is not None):
            parser.error("--short-read requires a single child --nonzero-offset without sparse, punch or worker-limit options")
        if args.short_read in EOF_TAILS and (args.read_first or args.replace_child_before_write):
            parser.error("EOF rows require writer-first without a same-file rewrite")
        if args.second_handle and (args.mode != "child" or not args.nonzero_offset or args.second_child
                                   or args.read_first or args.file_sync or args.punch):
            parser.error("--second-handle requires a writer-first child --nonzero-offset without other readers")
        if args.primary_reader and (args.mode != "child" or not args.sibling_writer or not args.nonzero_offset
                                    or args.second_child or args.catalog_during_barrier):
            parser.error("--primary-reader requires child --sibling-writer --nonzero-offset without --second-child or --catalog-during-barrier")
        if args.primary_reader and args.read_first and (args.sparse or args.second_handle or args.active_worker_limit is not None):
            parser.error("--primary-reader --read-first requires one writable direct handle without sparse or worker-limit options")
        if args.expect_wait and (not (args.file_sync or args.punch == "writer" or args.sparse or args.short_read
                                     or args.second_handle or args.primary_reader or args.writer_manifest
                                     or args.reader_manifest or args.overwrite_admission)
                                 or args.require_overlap):
            parser.error("--expect-wait needs a refusal control and cannot be combined with --require-overlap")
        if args.replace_child_before_write and (args.mode != "child" or args.read_first
                                               or (args.require_overlap and not args.second_child)):
            parser.error("--replace-child-before-write requires child write-first; --require-overlap then requires --second-child")
        scenario(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode,
                 args.require_overlap, args.read_first, args.replace_child_before_write,
                 args.active_worker_limit,
                 len(PREFIX) + (CHUNK // 2 if args.short_read == "crossing" else 0) if args.nonzero_offset else 0,
                 args.status_during_barrier, args.sibling_writer, args.observe_capacity,
                 args.second_child, args.append_writer, args.directory_sync, args.file_sync, args.expect_wait,
                 args.catalog_during_barrier, args.punch, args.second_file, args.placement, args.sparse,
                 args.short_read, args.second_handle, args.primary_reader, args.writer_manifest,
                 args.reader_manifest, args.overwrite_admission,
                 args.manifest_provider.resolve(strict=True) if args.manifest_provider else None,
                 args.manifest_error, args.manifest_close, args.manifest_death, args.manifest_owner_loss)
