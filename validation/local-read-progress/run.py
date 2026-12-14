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
    "overwrite-sync-whole": UPDATE[:CHUNK],
    "overwrite-sync-partial": MANIFEST_PATCH,
    "overwrite-sync-grow-tail": MANIFEST_PATCH,
    "overwrite-sync-grow-crossing": MANIFEST_PATCH,
    "overwrite-sync-crossing": MANIFEST_PATCH,
    "overwrite-sync-crossing-hole": MANIFEST_PATCH,
    "overwrite-admission": MANIFEST_PATCH,
    "overwrite-small": MANIFEST_PATCH[:2048],
    "overwrite-tiny": MANIFEST_PATCH[:1024],
    "overwrite-small-crossing": MANIFEST_PATCH[:2048],
    "overwrite-buffered": MANIFEST_PATCH,
    "overwrite-buffered-small": MANIFEST_PATCH[:2048],
    "overwrite-buffered-wide": MANIFEST_PATCH,
    "overwrite-buffered-within-chunk": MANIFEST_PATCH,
    "overwrite-buffered-within-chunk-small": MANIFEST_PATCH[:2048],
    "overwrite-eof": MANIFEST_PATCH,
    "overwrite-eof-crossing-tail": MANIFEST_PATCH,
    "overwrite-eof-earlier-chunk": MANIFEST_PATCH,
    "overwrite-eof-gap": MANIFEST_PATCH,
    "overwrite-eof-gap-crossing": MANIFEST_PATCH,
    "overwrite-eof-gap-new-chunk": MANIFEST_PATCH,
}
SYNC_OVERWRITE = ("overwrite-sync-whole", "overwrite-sync-partial",
                  "overwrite-sync-crossing", "overwrite-sync-crossing-hole",
                  "overwrite-sync-grow-tail", "overwrite-sync-grow-crossing")
BUFFERED_WITHIN_CHUNK = ("overwrite-buffered-within-chunk", "overwrite-buffered-within-chunk-small")
BUFFERED_OVERWRITE = ("overwrite-buffered", "overwrite-buffered-small", "overwrite-buffered-wide",
                      *BUFFERED_WITHIN_CHUNK)
# Both second writes overlap this range and also reach committed bytes.
FIRST_OVERWRITE = SECOND_FILE[:4096 + 1024]

APPEND_ADMISSION = {
    "append-admission": MANIFEST_PATCH,
    "append-mirror-conflict": MANIFEST_PATCH,
    "append-unaligned": MANIFEST_PATCH,
    "append-mirror-crossing-tail": MANIFEST_PATCH,
    "append-unaligned-small": MANIFEST_PATCH[:2048],
    "append-small-crossing": MANIFEST_PATCH[:2048],
    "append-enospc": MANIFEST_PATCH,
    "append-buffered": MANIFEST_PATCH,
    "append-buffered-crossing": MANIFEST_PATCH,
    "append-buffered-small": MANIFEST_PATCH[:2048],
}
BUFFERED_APPEND = ("append-buffered", "append-buffered-small", "append-buffered-crossing")
MIRROR_APPEND_CASES = ("append-admission", "append-unaligned", *BUFFERED_APPEND,
                       "append-mirror-conflict", "append-mirror-crossing-tail", "append-small-crossing")
def first_overwrite(kind, offset):
    if kind == "overwrite-buffered-wide":
        # The first edit covers the end of one chunk, all of the next,
        # and the start of the chunk containing the second edit.
        return offset - CHUNK - 4096, SECOND_FILE[:CHUNK + 8192]
    return offset - 4096, FIRST_OVERWRITE


def first_append(kind):
    if kind == "append-buffered-crossing":
        # The second append fills the remaining 16 KiB, then adds a new tail.
        return PREFIX[:CHUNK - len(MANIFEST_PATCH) // 2]
    return PREFIX[:4096]


BUFFERED_SHRINK = {"shrink-aligned": 2 * CHUNK, "shrink-partial": 2 * CHUNK + 4096}
SHRINK_TAIL = ("shrink-tail", "shrink-tail-cold")
SHRINK_OWNER_LOSS = "shrink-cold-owner-loss"
SHRINK_COLD_BATCH = ("shrink-cold-batch", "shrink-cold-removed", SHRINK_OWNER_LOSS)
SHRINK_COLD_SEAL = "shrink-cold-seal"
SHRINK_WARM_SEAL = "shrink-warm-seal"
SHRINK_ALIGNED_MANIFEST = ("shrink-aligned-warm-seal", "shrink-aligned-cold-seal")
MIRROR_SHRINK = (*SHRINK_ALIGNED_MANIFEST, SHRINK_WARM_SEAL, *SHRINK_TAIL, "shrink-partial")
SHRINK_ZERO_BATCH = "shrink-zero-cold-batch"
SHRINK_ZERO_MANIFEST = ("shrink-zero-warm-seal", "shrink-zero-cold-seal", SHRINK_ZERO_BATCH)
SHRINK = {**BUFFERED_SHRINK, "shrink-clean": 2 * CHUNK + 4096,
          **dict.fromkeys(SHRINK_ZERO_MANIFEST, 0),
          **dict.fromkeys(SHRINK_ALIGNED_MANIFEST, 2 * CHUNK),
          **dict.fromkeys((*SHRINK_TAIL, *SHRINK_COLD_BATCH, SHRINK_COLD_SEAL, SHRINK_WARM_SEAL), 2 * CHUNK + 4096)}
GROW_TAIL = ("grow-tail", "grow-tail-cold")
GROW_WARM_SEAL = "grow-warm-tail-seal"
WARM_TAIL_SEAL = (SHRINK_WARM_SEAL, GROW_WARM_SEAL)
GROW_WITHIN_TAIL = ("grow-within-tail", "grow-within-tail-large", "grow-within-tail-warm")
GROW_COLD_BATCH = ("grow-cold-batch", "grow-cold-prefix")
GROW_ALIGNED_ROWS = ("grow-aligned-cold", "grow-aligned-large")
GROW_COLD_SEAL = "grow-cold-seal"
GROW_COLD_TAIL_SEAL = "grow-cold-tail-seal"
GROW_COUNTED_MANIFEST = (GROW_COLD_SEAL, GROW_COLD_TAIL_SEAL)
COUNTED_MANIFEST = (*GROW_COUNTED_MANIFEST, SHRINK_COLD_SEAL)
GROW_SECOND_MANIFEST = ("grow-second-manifest", "grow-second-manifest-cold")
GROW = {**dict.fromkeys(("grow-clean", "grow-aligned", "grow-aligned-large", *GROW_TAIL,
                        GROW_WARM_SEAL, *GROW_SECOND_MANIFEST),
                       len(PAYLOAD) + CHUNK + 8192),
        **dict.fromkeys((*GROW_COLD_BATCH, "grow-aligned-cold", *GROW_COUNTED_MANIFEST), 5 * CHUNK + 8192),
        "grow-within-tail": 3 * CHUNK + 8192,
        "grow-within-tail-large": len(PAYLOAD) + 8192,
        "grow-within-tail-warm": len(PAYLOAD) + 8192}
RESIZE = {**SHRINK, **GROW}
KEEP_SIZE_ALLOCATE = ("allocate-keep-size", "allocate-keep-size-eight", "allocate-keep-size-short-tail")
ALLOCATE = ("allocate-aligned", "allocate-short-tail", *KEEP_SIZE_ALLOCATE)
SPARSE_SEEK = ("seek-data", "seek-hole", "seek-data-buffered")
PUNCH_SINGLE_EDGE = "punch-single-edge"
PUNCH_CONFLICT = "punch-conflicting-rewrite"
PUNCH_PAIR_EDGES = ("punch-pair-left", "punch-pair-right")
PUNCH_PAIR_HOLES = {"punch-pair-left-hole": 0, "punch-pair-right-hole": 2 * CHUNK}
ZERO_RANGE_HOLES = {"zero-range-left-hole": 0, "zero-range-right-hole": CHUNK}
RANGE_HOLES = PUNCH_PAIR_HOLES | ZERO_RANGE_HOLES
PUNCH_MIXED_EDGES = ("punch-one-aligned-edge", "punch-end-aligned")
PUNCH_CLIPPED_EDGE = "punch-clipped-edge"
PUNCH_SHORT_TAIL = "punch-clipped-short-tail"
PUNCH_SHORT_TAIL_WHOLE = "punch-clipped-whole-short-tail"
PUNCH_SHORT_TAIL_BUFFERED = "punch-clipped-buffered-short-tail"
PUNCH_ADMISSION = {"punch-aligned": (0, CHUNK), "punch-partial": (4096, CHUNK),
                   PUNCH_SINGLE_EDGE: (4096, 4096), PUNCH_CONFLICT: (4096, 4096),
                   **dict.fromkeys((*PUNCH_PAIR_EDGES, *PUNCH_PAIR_HOLES), (4096, 2 * CHUNK)),
                   "punch-one-aligned-edge": (0, CHUNK + 4096),
                   "punch-end-aligned": (4096, 2 * CHUNK - 4096),
                   "punch-past-eof": (7 * CHUNK, 2 * CHUNK),
                   PUNCH_CLIPPED_EDGE: (6 * CHUNK + 4096, 3 * CHUNK),
                   PUNCH_SHORT_TAIL: (6 * CHUNK + 4096, 3 * CHUNK),
                   PUNCH_SHORT_TAIL_WHOLE: (7 * CHUNK, CHUNK),
                   PUNCH_SHORT_TAIL_BUFFERED: (7 * CHUNK, CHUNK)}
ZERO_RANGE_EDGES = {"zero-range-one-edge": 0, "zero-range-partial": 0, "zero-range-partial-right": CHUNK,
                    "zero-range-clipped": 0,
                    "zero-range-left-hole": CHUNK, "zero-range-right-hole": 0}
ZERO_RANGE_GROWTH = ("zero-range-grow", "zero-range-grow-cross-eof")
ZERO_RANGE_ADMISSION = {"zero-range-aligned": (0, CHUNK),
                        "zero-range-one-edge": (4096, CHUNK - 4096),
                        "zero-range-partial": (4096, CHUNK),
                        "zero-range-partial-right": (4096, CHUNK),
                        **dict.fromkeys(ZERO_RANGE_HOLES, (4096, CHUNK)),
                        "zero-range-clipped": (4096, len(PAYLOAD)),
                        "zero-range-grow": (CHUNK, CHUNK),
                        "zero-range-grow-cross-eof": (-2 * CHUNK, 3 * CHUNK)}
MIRROR_RANGE_EDITS = ("punch-aligned", "punch-partial", PUNCH_SHORT_TAIL_WHOLE,
                      PUNCH_SINGLE_EDGE, *PUNCH_PAIR_EDGES, *PUNCH_PAIR_HOLES, "punch-one-aligned-edge",
                      *ZERO_RANGE_EDGES, "zero-range-aligned")
SHRINK_TAIL_WITNESS = b"tidefs:truncate:retained-tail"
SPARSE_START = 3 * CHUNK
SPARSE_PAYLOAD = HOLE[:SPARSE_START] + PAYLOAD[:CHUNK] + HOLE[SPARSE_START + CHUNK:]

PLACEMENT = {}
for which in ("A", "B"):
    witness = f"tidefs:ordinary:placement:file:{which}!".encode()
    PLACEMENT[f"write-{which}"] = witness + hashlib.shake_256(witness).digest(4096 - len(witness))


def punch(fd, offset, length):
    fallocate_range(fd, 0x03, offset, length)  # PUNCH_HOLE | KEEP_SIZE


def fallocate_range(fd, mode, offset, length):
    libc = ctypes.CDLL(None, use_errno=True)
    fallocate = libc.fallocate64
    fallocate.argtypes = (ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64)
    if fallocate(fd, mode, offset, length) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))


def resize_size(kind, offset):
    return 0 if kind in SHRINK_ZERO_MANIFEST else offset + RESIZE[kind]


def actor(kind, path, offset, keep_open, read_len, second_handle):
    if kind in SPARSE_SEEK:
        dirty = kind == "seek-data-buffered"
        with open(path, "r+b" if dirty else "rb", buffering=0) as f:
            print("open", flush=True)
            if dirty:
                assert sys.stdin.buffer.read(1) == b"g"
                assert os.pwrite(f.fileno(), UPDATE[:4096], offset + CHUNK) == 4096
                print("staged", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            if kind == "seek-hole":
                assert os.lseek(f.fileno(), offset + SPARSE_START + 4096, os.SEEK_HOLE) == offset + SPARSE_START + CHUNK
            else:
                assert os.lseek(f.fileno(), offset, os.SEEK_DATA) == offset + (CHUNK if dirty else SPARSE_START)
            if dirty:
                os.fsync(f.fileno())
            print("verified", flush=True)
    elif kind in ("read", "read-writable", "read-replaced", "read-second", "read-punched", "read-second-file", "read-sparse", "read-hole", *EOF_TAILS):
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
            if kind in SYNC_OVERWRITE:
                assert sys.stdin.buffer.read(1) == b"g"
                payload = OVERWRITE_ADMISSION[kind]
                assert os.pwrite(f.fileno(), payload, offset) == len(payload)
                print("written", flush=True)
            elif kind in BUFFERED_APPEND:
                assert sys.stdin.buffer.read(1) == b"g"
                first = first_append(kind)
                assert f.write(first) == len(first)
                print("staged", flush=True)
            elif kind in (*BUFFERED_OVERWRITE, PUNCH_SHORT_TAIL_BUFFERED):
                assert sys.stdin.buffer.read(1) == b"g"
                start, first = first_overwrite(kind, offset)
                assert os.pwrite(f.fileno(), first, start) == len(first)
                print("staged", flush=True)
            elif kind in BUFFERED_SHRINK:
                assert sys.stdin.buffer.read(1) == b"g"
                assert os.pwrite(f.fileno(), UPDATE[:CHUNK], offset) == CHUNK
                print("staged", flush=True)
            assert sys.stdin.buffer.read(1) == b"g"
            if kind in RESIZE:
                os.ftruncate(f.fileno(), resize_size(kind, offset))
                print("truncated", flush=True)
                os.fsync(f.fileno())
                print("verified", flush=True)
                return
            if kind == "append":
                f.seek(0)
            if kind == "punch-writer":
                punch(f.fileno(), offset, len(HOLE))
                print("punched", flush=True)
            elif kind in PUNCH_ADMISSION:
                start, length = PUNCH_ADMISSION[kind]
                punch(f.fileno(), offset + start, length)
                print("punched", flush=True)
            elif kind in ZERO_RANGE_ADMISSION:
                start, length = ZERO_RANGE_ADMISSION[kind]
                flags = 0x10 if kind in ZERO_RANGE_GROWTH else 0x11  # ZERO_RANGE, optionally KEEP_SIZE
                fallocate_range(f.fileno(), flags, offset + start, length)
                print("zeroed", flush=True)
            elif kind in ALLOCATE:
                fallocate_range(f.fileno(), 0x01 if kind in KEEP_SIZE_ALLOCATE else 0,
                                offset + CHUNK, CHUNK)
                print("allocated", flush=True)
            elif kind == "rewrite-punch-chunk":
                assert os.pwrite(f.fileno(), UPDATE[:CHUNK], offset) == CHUNK
            elif kind == "manifest-writer":
                assert os.pwrite(f.fileno(), MANIFEST_PATCH, CHUNK + CHUNK // 4) == len(MANIFEST_PATCH)
                print("staged", flush=True)
                assert sys.stdin.buffer.read(1) == b"g"
            elif kind in SYNC_OVERWRITE:
                pass  # The pwrite completed before the probe was armed.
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
            os.fsync(f.fileno())
            print("verified", flush=True)


def scenario(cli, work, mode, require_overlap, read_first, replace_child, active_worker_limit,
             offset, status_mode, sibling_writer, observe_capacity, second_child, append_writer,
             directory_sync, file_sync, expect_wait, catalog_mode, punch_mode, second_file, placement, sparse,
             short_read, second_handle, primary_reader, writer_manifest, reader_manifest, overwrite_admission,
             old_manifest_reads, view_policy, mirror):
    clean_env = dict(os.environ)
    zero_reader = punch_mode in ("zero-reader", "zero-refuse")
    zero_refused = punch_mode == "zero-refuse"
    edit_reader = punch_mode == "reader" or zero_reader
    crossing_hole = overwrite_admission == "overwrite-sync-crossing-hole"
    grow_sync_tail = {"overwrite-sync-grow-tail": CHUNK // 2,
                      "overwrite-sync-grow-crossing": CHUNK - len(MANIFEST_PATCH) // 2}.get(overwrite_admission, 0)
    offset += grow_sync_tail
    if overwrite_admission == "overwrite-sync-crossing" or crossing_hole:
        offset -= len(MANIFEST_PATCH) // 2
        if crossing_hole:
            offset += CHUNK
    if overwrite_admission in BUFFERED_WITHIN_CHUNK:
        offset += 16 * 1024
    if overwrite_admission == "overwrite-small-crossing":
        offset -= 1024
    if overwrite_admission in ("overwrite-eof", "overwrite-eof-gap"):
        offset += CHUNK // 2
    elif overwrite_admission in ("overwrite-eof-crossing-tail", "overwrite-eof-earlier-chunk"):
        offset += CHUNK - len(MANIFEST_PATCH) // 2
    elif overwrite_admission == "overwrite-eof-gap-crossing":
        # Same 4 KiB gap, but the write extends beyond the old EOF chunk.
        offset += CHUNK - len(MANIFEST_PATCH) // 2
    elif overwrite_admission == "overwrite-eof-gap-new-chunk":
        # Leave 4 KiB in the old chunk and 4 KiB in the next before writing.
        offset += CHUNK + 4096
    if overwrite_admission in (*SHRINK_COLD_BATCH, *GROW_COLD_BATCH, "grow-aligned-cold", "grow-within-tail",
                               SHRINK_ZERO_BATCH, *COUNTED_MANIFEST):
        # Seven materialized rows before resize.
        offset = 3 * CHUNK
    pressure = overwrite_admission == "append-enospc"
    append_conflict = overwrite_admission == "append-mirror-conflict"
    clean_env.pop("LD_PRELOAD", None)
    clean_env.pop("TIDEFS_CONTENT_CHUNK_SIZE", None)
    env = dict(clean_env, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32)
    row = Path(tempfile.mkdtemp(prefix="local-read-progress-", dir=work))
    mnt = row / "mnt"
    mnt.mkdir()
    name = "qaprog" + secrets.token_hex(4)
    member = row / "member"
    members = [member, row / "peer"] if mirror else [member]
    for path in members:
        with path.open("xb") as f:
            f.truncate((64 if pressure else 256) << 20)
    arm, ready, release = (row / key for key in ("arm", "ready", "release"))
    placed_b = row / "placed-b"
    os.mkfifo(release, 0o600)
    dual_cut = read_first and second_child
    hold_sync = dual_cut or writer_manifest
    sync_arm, sync_ready, sync_release = (row / key for key in ("sync-arm", "sync-ready", "sync-release"))
    if hold_sync:
        os.mkfifo(sync_release, 0o600)
    interposer = row / "stall.so"
    sp.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
            "-o", interposer, Path(__file__).with_name("stall.c"), "-ldl"],
           check=True, timeout=30, env=clean_env)
    owner = writer = reader = other_reader = file_reader = blocker = None
    competing_append = None
    pending_status = []

    def ctl(*args):
        return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)

    def ok(*args):
        result = ctl(*args)
        assert result.returncode == 0, (args, result.stderr, result.stdout)

    def export():
        deadline = time.monotonic() + 10
        refusal = f"pool '{name}' export refused: FUSE path {mnt}"
        drain = " was detached but its carrier is still draining;"
        while True:
            reply = ctl("pool", "export", name)
            if reply.returncode == 0:
                break
            assert (owner.poll() is None and time.monotonic() < deadline
                    and any(refusal + suffix + drain in reply.stderr for suffix in ("", "/child", "/other"))), (
                        reply.stderr, reply.stdout)
            print("retrying export while its detached FUSE carrier drains", flush=True)
        assert owner.wait(timeout=15) == 0 and not os.path.ismount(mnt)

    def mount(phase, child_env):
        with (row / f"{phase}.log").open("xb") as log:
            limit = [] if active_worker_limit is None else ["--active-worker-limit", str(active_worker_limit)]
            process = sp.Popen([cli, "pool", "import", name, "--foreground",
                                  "--mountpoint", mnt, *limit, "--devices", *members],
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
    other_dir = mnt / "other" if second_child or writer_manifest else mnt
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
        redundancy = ["--redundancy", "replicated=2"] if mirror else []
        ok("pool", "create", name, "--file-devices", "--no-mount", "--devices", *members, *redundancy)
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
        if overwrite_admission == "overwrite-sync-crossing" or crossing_hole:
            prefix = PREFIX  # Keep the seed aligned; only the edit crosses the boundary.
        if crossing_hole:
            window = PAYLOAD[:CHUNK] + bytes(CHUNK) + PAYLOAD[2 * CHUNK:]
        if grow_sync_tail:
            prefix, window = PREFIX, PAYLOAD[:grow_sync_tail]
            assert len(prefix) + len(window) == offset
        readable = prefix + (SPARSE_PAYLOAD if overwrite_admission in SPARSE_SEEK else window)
        if overwrite_admission in ALLOCATE:
            tail = 4096 if overwrite_admission.endswith("short-tail") else 0
            if overwrite_admission in ("allocate-keep-size", "allocate-keep-size-short-tail"):
                # The cold verification budget includes at most seven data chunks.
                tail += CHUNK
            readable = readable[:offset - tail]
        if overwrite_admission in ZERO_RANGE_GROWTH:
            # Keep the cold manifest within the existing seven-chunk budget.
            readable = readable[:offset - CHUNK]
        if overwrite_admission in (PUNCH_SHORT_TAIL, PUNCH_SHORT_TAIL_WHOLE, PUNCH_SHORT_TAIL_BUFFERED):
            readable = readable[:-(CHUNK // 2)]
        if overwrite_admission in (PUNCH_SINGLE_EDGE, PUNCH_CONFLICT, *PUNCH_PAIR_EDGES, *PUNCH_PAIR_HOLES, *PUNCH_MIXED_EDGES,
                                   PUNCH_CLIPPED_EDGE, PUNCH_SHORT_TAIL):
            witness_offset = offset + {"punch-pair-right": 2 * CHUNK,
                                       "punch-pair-left-hole": 2 * CHUNK,
                                       "punch-one-aligned-edge": CHUNK,
                                       PUNCH_CLIPPED_EDGE: 6 * CHUNK,
                                       PUNCH_SHORT_TAIL: 6 * CHUNK}.get(overwrite_admission, 0)
            witness_end = witness_offset + len(SHRINK_TAIL_WITNESS)
            readable = readable[:witness_offset] + SHRINK_TAIL_WITNESS + readable[witness_end:]
        if overwrite_admission in RANGE_HOLES:
            hole_start = offset + RANGE_HOLES[overwrite_admission]
            readable = readable[:hole_start] + bytes(CHUNK) + readable[hole_start + CHUNK:]
        if overwrite_admission in ZERO_RANGE_EDGES:
            witness_offset = offset + ZERO_RANGE_EDGES[overwrite_admission]
            witness_end = witness_offset + len(SHRINK_TAIL_WITNESS)
            readable = readable[:witness_offset] + SHRINK_TAIL_WITNESS + readable[witness_end:]
        if overwrite_admission in (*SHRINK_COLD_BATCH, SHRINK_COLD_SEAL, SHRINK_ZERO_BATCH):
            readable = readable[:7 * CHUNK]
        if overwrite_admission in (*SHRINK_TAIL, *SHRINK_COLD_BATCH):
            tail_start = offset + 2 * CHUNK
            if overwrite_admission in ("shrink-cold-removed", SHRINK_OWNER_LOSS):
                tail_start += CHUNK
            readable = readable[:tail_start] + SHRINK_TAIL_WITNESS + readable[tail_start + len(SHRINK_TAIL_WITNESS):]
        if overwrite_admission in ("overwrite-eof", "overwrite-eof-crossing-tail"):
            readable = readable[:offset + 4096]
        elif overwrite_admission == "overwrite-eof-earlier-chunk":
            readable = readable[:offset + len(MANIFEST_PATCH) // 2 + 4096]
        elif overwrite_admission in ("overwrite-eof-gap", "overwrite-eof-gap-crossing"):
            readable = readable[:offset - 4096]
        elif overwrite_admission == "overwrite-eof-gap-new-chunk":
            readable = readable[:offset - 8192]
        if overwrite_admission in ("append-unaligned", "append-unaligned-small", "append-enospc", "grow-clean"):
            readable += PREFIX[:4096]
        if overwrite_admission == "append-small-crossing":
            readable = readable[:-1024]
        if overwrite_admission == "append-mirror-crossing-tail":
            # Keep the same 32 KiB request as append-unaligned but leave
            # only half that space in the old tail chunk.
            readable = readable[:-len(MANIFEST_PATCH) // 2]
        if overwrite_admission == "grow-within-tail":
            readable = readable[:6 * CHUNK]
        if overwrite_admission in (*GROW_TAIL, *GROW_WITHIN_TAIL, GROW_WARM_SEAL):
            readable += SHRINK_TAIL_WITNESS + PREFIX[len(SHRINK_TAIL_WITNESS):4096]
        if overwrite_admission in GROW_COLD_BATCH:
            tail_start = 6 * CHUNK
            readable = readable[:tail_start + 4096]
            witness_start = CHUNK if overwrite_admission == "grow-cold-prefix" else tail_start
            readable = (readable[:witness_start] + SHRINK_TAIL_WITNESS
                        + readable[witness_start + len(SHRINK_TAIL_WITNESS):])
        if overwrite_admission == GROW_COLD_SEAL:
            readable = readable[:7 * CHUNK]
        if overwrite_admission == GROW_COLD_TAIL_SEAL:
            readable = readable[:6 * CHUNK + 4096]
        if overwrite_admission in GROW_ALIGNED_ROWS:
            if overwrite_admission == "grow-aligned-cold":
                readable = readable[:7 * CHUNK]
            witness_end = CHUNK + len(SHRINK_TAIL_WITNESS)
            readable = readable[:CHUNK] + SHRINK_TAIL_WITNESS + readable[witness_end:]
        old_writer = PREFIX + UPDATE + PAYLOAD if punch_mode == "writer" else b"old"
        if placement:
            readable = old_writer = bytes(4096)
        if writer_manifest:
            old_writer = PREFIX[:3 * CHUNK]
        files = [(read_dir / "readable", readable),
                 (writer_path, old_writer if active_worker_limit is None else b"")]
        if second_child or writer_manifest:
            ok("dataset", "create", "filesystem", name + "/other")
            assert os.path.ismount(other_dir)
            files.append((blocker_path, b"old") if writer_manifest
                         else (other_dir / "readable", PREFIX + SECOND_PAYLOAD))
        if second_file:
            files.append((read_dir / "second-file", PREFIX + SECOND_FILE))
        for path, data in files:
            with path.open("xb") as f:
                if zero_reader and path == second_path:
                    if zero_refused:
                        f.write(data)
                        # The requested reservation cannot fit on this 256 MiB member.
                        f.truncate(512 << 20)
                    else:
                        # Leave one hole inside the zero range, between materialized rows.
                        f.write(data[:offset + CHUNK])
                        f.seek(CHUNK, os.SEEK_CUR)
                        f.write(data[offset + 2 * CHUNK:])
                elif (crossing_hole or overwrite_admission in RANGE_HOLES) and path == read_dir / "readable":
                    if crossing_hole:
                        hole_start = len(PREFIX) + CHUNK
                    f.write(data[:hole_start])
                    f.seek(CHUNK, os.SEEK_CUR)
                    f.write(data[hole_start + CHUNK:])
                elif (sparse or overwrite_admission in SPARSE_SEEK) and path == read_dir / "readable":
                    f.write(PREFIX)
                    if sparse == "one" or overwrite_admission in SPARSE_SEEK:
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
        if zero_reader or overwrite_admission in (*ZERO_RANGE_ADMISSION, *ALLOCATE, *PUNCH_PAIR_HOLES):
            original_blocks = second_path.stat().st_blocks
            assert original_blocks > 0
        if crossing_hole or overwrite_admission in RANGE_HOLES:
            with (read_dir / "readable").open("rb") as f:
                assert os.lseek(f.fileno(), hole_start - 1, os.SEEK_HOLE) == hole_start
                assert os.lseek(f.fileno(), hole_start, os.SEEK_DATA) == hole_start + CHUNK
        export()
        child_env = dict(env, LD_PRELOAD=str(interposer), TIDEFS_TEST_STALL_MEMBER=str(member),
                         TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(ready),
                         TIDEFS_TEST_STALL_RELEASE=str(release))
        if placement:
            child_env["TIDEFS_TEST_PLACED_B"] = str(placed_b)
        if overwrite_admission in (*SHRINK_TAIL, *SHRINK_COLD_BATCH, *GROW_TAIL, *GROW_COLD_BATCH,
                                   *GROW_ALIGNED_ROWS, *GROW_WITHIN_TAIL, PUNCH_SINGLE_EDGE, PUNCH_CONFLICT,
                                   *PUNCH_PAIR_EDGES, *PUNCH_PAIR_HOLES, *PUNCH_MIXED_EDGES, PUNCH_CLIPPED_EDGE, PUNCH_SHORT_TAIL,
                                   *ZERO_RANGE_EDGES):
            child_env["TIDEFS_TEST_STALL_MANIFEST"] = "shrink-tail"
        elif overwrite_admission in (*KEEP_SIZE_ALLOCATE, "zero-range-grow",
                                     *GROW_SECOND_MANIFEST, *COUNTED_MANIFEST, *WARM_TAIL_SEAL,
                                     *SHRINK_ALIGNED_MANIFEST, *SHRINK_ZERO_MANIFEST):
            child_env["TIDEFS_TEST_STALL_MANIFEST"] = "second"
        elif reader_manifest or overwrite_admission:
            child_env["TIDEFS_TEST_STALL_MANIFEST"] = "first"
        elif read_first:
            child_env["TIDEFS_TEST_STALL_READ"] = "1"
        if mirror:
            child_env["TIDEFS_TEST_STALL_MEMBER"] = str(members[1])
            if overwrite_admission in (*SHRINK_ALIGNED_MANIFEST, SHRINK_WARM_SEAL):
                # Hold the peer's first manifest. The shrink-tail cases
                # instead match a marker in the data chunk containing new EOF.
                child_env["TIDEFS_TEST_STALL_MANIFEST"] = "first"
        if overwrite_admission in SYNC_OVERWRITE and overwrite_admission != "overwrite-sync-whole":
            # Find this exact old chunk on the peer after exporting the seed.
            # A large read elsewhere in the operation does not count.
            with members[1].open("rb") as peer, mmap.mmap(peer.fileno(), 0, access=mmap.ACCESS_READ) as media:
                witness = PAYLOAD[:grow_sync_tail or CHUNK]
                at = media.find(witness)
                assert at >= 140 and media.find(witness, at + 1) == -1
                assert media[at - 140:at - 132] == b"VLOSREC1"
                assert media[at - 44:at - 36] == b"VFSCHNK1"
                seed_index = len(PREFIX) // CHUNK
                assert int.from_bytes(media[at - 16:at - 8], "little") == seed_index
                (row / "chunk-offset").write_text(str(at - 44))
            del child_env["TIDEFS_TEST_STALL_MANIFEST"]
            child_env.update(TIDEFS_TEST_STALL_READ="1", TIDEFS_TEST_STALL_READ_MIN=str(1 << 30),
                             TIDEFS_TEST_STALL_EXACT_READ_OFFSET=str(row / "chunk-offset"))
        if writer_manifest:
            child_env["TIDEFS_TEST_STALL_MANIFEST"] = writer_manifest
        manifest_trace = row / "old-manifest-reads"
        if old_manifest_reads is not None:
            child_env["TIDEFS_TEST_OLD_MANIFEST_READS"] = str(manifest_trace)
        if hold_sync:
            child_env.update(TIDEFS_TEST_SYNC_ARM=str(sync_arm), TIDEFS_TEST_SYNC_READY=str(sync_ready),
                             TIDEFS_TEST_SYNC_RELEASE=str(sync_release))
        owner = mount("cold", child_env)
        wait_ready(owner)
        if active_worker_limit is not None:
            rejected = ctl("pool", "import", name, "--foreground", "--mountpoint", mnt,
                           "--active-worker-limit", "4", "--devices", member)
            assert rejected.returncode != 0 and "another owner holds the Pool" in rejected.stderr, rejected
            assert not worker_threads(("tidefs-read-", "tidefs-write-", "tidefs-csum-"))
        if catalog_mode == "published":
            # Do not prime inventory. A child write completed after cold import
            # must be visible to the first inventory call under the held writer.
            published_file = read_dir / "space-publication"
            published_payload = b"accepted before the other dataset's held write" * 1024
            published_file.write_bytes(published_payload)
            result = ctl("fs", "get", name + "/child", "space.used", "--json")
            assert result.returncode == 0, (result.stdout, result.stderr)
            published_child_used = json.loads(result.stdout)["value"]
            assert published_child_used >= len(published_payload)
        # Open handles in advance so only READ, not LOOKUP or OPEN, is probed.
        if placement:
            writer = start("write-A", writer_path)
        elif writer_manifest:
            writer = start("manifest-writer", writer_path)
            blocker = start("write", blocker_path)
            assert select([blocker.stdout], [], [], 5)[0]
            assert blocker.stdout.readline() == b"open\n"
        elif directory_sync == "dirty":
            (write_dir / "pending").mkdir()
            writer = start("dirsync", write_dir)
        elif punch_mode == "writer":
            writer = start("punch-writer", writer_path)
        elif overwrite_admission == PUNCH_CONFLICT:
            writer = start("rewrite-punch-chunk", second_path)
        elif pressure:
            writer = start("pressure-writer", writer_path)
        else:
            writer = start("append" if append_writer else "write", writer_path)
        read_kind = ("read-punched" if edit_reader and not zero_refused else "read-replaced" if replace_child
                     else "read-writable" if reader_manifest or (primary_reader and read_first)
                     else short_read if short_read in EOF_TAILS
                     else {"one": "read-sparse", "empty": "read-hole"}.get(sparse, "read"))
        reader = start(overwrite_admission or ("write-B" if placement else read_kind), second_path,
                       keep_open=bool(second_file))
        for process in (writer, reader):
            assert select([process.stdout], [], [], 5)[0]
            assert process.stdout.readline() == b"open\n"
        if append_conflict:
            competing_append = start("append", second_path)
            assert select([competing_append.stdout], [], [], 5)[0]
            assert competing_append.stdout.readline() == b"open\n"
        if second_file:
            file_reader = start("read-second-file", read_dir / "second-file", keep_open=True)
            assert select([file_reader.stdout], [], [], 5)[0]
            assert file_reader.stdout.readline() == b"open\n"
        if second_child:
            other_reader = start("read-second", other_dir / "readable")
            assert select([other_reader.stdout], [], [], 5)[0]
            assert other_reader.stdout.readline() == b"open\n"
        if view_policy:
            result = ctl("pool", "status", name, "--json")
            assert result.returncode == 0, (result.stderr, result.stdout)
            status = json.loads(result.stdout)
            expected = "reserved" if view_policy == "admit" else "bypassed"
            assert status["mounted_cache_host_admission"] == expected, status
            cache = status["mounted_inode_cache"]
            if view_policy == "deny":
                assert cache["limit_bytes"] == cache["retained_bytes"] == 0, cache
                assert cache["datasets"] == [], cache
            print(f"mounted inode policy: {expected}, retained={cache['retained_bytes']}", flush=True)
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
        if edit_reader:
            # Keep the original reader open to check its admission after the edit.
            with second_path.open("r+b", buffering=0) as f:
                if zero_refused:
                    before = os.fstat(f.fileno())
                    try:
                        fallocate_range(f.fileno(), 0x11, offset, before.st_size - offset)
                    except OSError as error:
                        assert error.errno == errno.ENOSPC, error
                    else:
                        raise AssertionError("oversized zero reservation succeeded")
                    after = os.fstat(f.fileno())
                    assert (before.st_size, before.st_blocks) == (after.st_size, after.st_blocks)
                    print("zero reservation refused with ENOSPC", flush=True)
                else:
                    if zero_reader:
                        fallocate_range(f.fileno(), 0x11, offset, len(HOLE))
                    else:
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
        if overwrite_admission in ("shrink-tail", "grow-tail", "grow-within-tail-warm", "grow-second-manifest",
                                   *WARM_TAIL_SEAL, "shrink-aligned-warm-seal", "shrink-zero-warm-seal"):
            # Populate the exact allocation cache through a real write and
            # sync, without replacing the selected tail chunk.
            with second_path.open("r+b", buffering=0) as f:
                assert os.pwrite(f.fileno(), UPDATE[:CHUNK], offset) == CHUNK
                os.fsync(f.fileno())
            readable = readable[:offset] + UPDATE[:CHUNK] + readable[offset + CHUNK:]
        if overwrite_admission in (*BUFFERED_APPEND, *BUFFERED_OVERWRITE, *BUFFERED_SHRINK,
                                    PUNCH_SHORT_TAIL_BUFFERED, "seek-data-buffered"):
            reader.stdin.write(b"g")
            reader.stdin.flush()
            assert select([reader.stdout], [], [], 5)[0] and reader.stdout.readline() == b"staged\n"
        if overwrite_admission in SYNC_OVERWRITE:
            reader.stdin.write(b"g")
            reader.stdin.flush()
            assert select([reader.stdout], [], [], 5)[0] and reader.stdout.readline() == b"written\n"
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
                process = sp.Popen([cli, *query, "--units=raw", *arguments], env=env,
                                   stdout=sp.PIPE, stderr=sp.PIPE, text=True)
                pending_status.append(process)
                try:
                    stdout, stderr = process.communicate(timeout=1.5)
                except sp.TimeoutExpired:
                    assert expected == "blocked", "live query waited behind the barrier"
                else:
                    if expected in ("ready", "published"):
                        assert process.returncode == 0 and not stderr, (stdout, stderr)
                        if arguments:
                            reply = json.loads(stdout)
                            assert reply["ok"] and reply["pool"] == name, reply
                            rows = {item["name"]: item for item in reply["items"]}
                            for dataset, mountpoint in ((name, mnt), (name + "/child", read_dir)):
                                item = rows[dataset]
                                assert item["mountpoint"] == str(mountpoint), item
                                assert item["type"] == "filesystem", item
                                if expected == "published":
                                    assert item.get("space_sample") == "published", item
                                    assert item["used"] > 0 and item["available"] > 0, item
                                    if dataset == name + "/child":
                                        assert item["used"] == published_child_used, item
                                else:
                                    assert item["used"] is None and item["available"] is None, item
                        else:
                            rows = {line.split()[0]: line.split()[1:] for line in stdout.splitlines()}
                            for dataset, mountpoint in ((name, mnt), (name + "/child", read_dir)):
                                cells = ["-", "-"]
                                if expected == "published":
                                    cells = rows[dataset][1:3]
                                    assert all(cell.isdecimal() and int(cell) > 0 for cell in cells), rows
                                    if dataset == name + "/child":
                                        assert int(cells[0]) == published_child_used, rows
                                assert rows[dataset] == ["filesystem", *cells, str(mountpoint)], rows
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

        probe_untouched_first = replace_child or edit_reader
        if file_reader and probe_untouched_first:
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
            # Allow the peer-range writer to reach its real fsync on a busy
            # guest. Both arms still wait less than the interposer's 15 s gate.
            timeout = 5 if mirror and overwrite_admission in (*MIRROR_RANGE_EDITS, *SPARSE_SEEK, *MIRROR_SHRINK) else 1.5
            completed = bool(select([second.stdout], [], [], timeout)[0])
        if completed and not pressure:
            assert second.stdout.readline() == b"verified\n"
        if file_reader and not probe_untouched_first:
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
        if competing_append:
            competing_append.stdin.write(b"g")
            competing_append.stdin.flush()
            assert not select([competing_append.stdout], [], [], .5)[0], "same-file append replied during the hold"
            assert not select([reader.stdout], [], [], 0)[0], "held append replied before release"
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
            export()
            print(f"{'primary' if primary_reader else mode}: synced writer and exact pre-truncate file recovered after SIGKILL")
            return
        if overwrite_admission in SYNC_OVERWRITE:
            assert not select([reader.stdout], [], [], 0)[0], "child fsync replied before releasing its manifest"
        if dual_cut:
            assert not select([writer.stdout, reader.stdout], [], [], 0)[0], "a held operation replied early"
        if blocker:
            assert not select([writer.stdout, blocker.stdout], [], [], 0)[0], "a held writer replied early"
        if hold_sync:
            os.write(sync_gate, b"g")
        os.write(gate, b"g")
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
        if competing_append:
            assert competing_append.wait(timeout=15) == 0
            assert competing_append.stdout.read() == b"verified\n"
        if old_manifest_reads is not None:
            actual = len(manifest_trace.read_bytes())
            print(f"old manifest physical reads: {actual}", flush=True)
            assert actual == old_manifest_reads, (actual, old_manifest_reads)
        if pressure:
            assert writer.stdout.read() == b"verified\n"
            print(f"append returned ENOSPC before {funded} accepted root bytes were synced")
        elif overwrite_admission in RESIZE:
            assert reader.stdout.read() == b"truncated\nverified\n"
        elif overwrite_admission in PUNCH_ADMISSION:
            assert reader.stdout.read() == b"punched\nverified\n"
        elif overwrite_admission in ZERO_RANGE_ADMISSION:
            assert reader.stdout.read() == b"zeroed\nverified\n"
        elif overwrite_admission in ALLOCATE:
            assert reader.stdout.read() == b"allocated\nverified\n"
        elif overwrite_admission in SPARSE_SEEK:
            assert reader.stdout.read() == b"verified\n"
        elif overwrite_admission in SYNC_OVERWRITE:
            assert reader.stdout.read() == b"verified\n"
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
            if overwrite_admission == PUNCH_CONFLICT:
                return  # Both changes are checked together on reopen.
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
                    if catalog_mode == "published":
                        assert item["space_sample"] == "published", item
            else:
                assert reply["owner_kind"] == "fuse" and reply["members_present"] == 1, reply
                assert reply["physical_capacity"]["total_bytes"] > 0 and reply["carrier_statfs"]["total_blocks"] > 0, reply
            print(f"mounted text and JSON query: {expected} during barrier and after release")
        if active_worker_limit is not None:
            with (mnt / "second").open("xb") as f:
                f.write(UPDATE)
                f.flush()
                os.fsync(f.fileno())
            assert len(worker_threads("tidefs-write-")) == expected
            scrub = ctl("pool", "scrub", name)
            assert scrub.returncode == 0, scrub
            assert len(worker_threads("tidefs-scrub-")) == expected
        export()
        observer = "same-inode sync" if overwrite_admission == PUNCH_CONFLICT else "write" if read_first else "read"
        if not (placement or pressure):
            print(f"{'primary' if primary_reader else mode}: {observer} "
                  f"{'completed during stall' if completed else 'blocked until release'}")
        if other_reader:
            print(f"second child: read {'completed during stall' if other_completed else 'blocked until release'}")
            if require_overlap:
                assert other_completed, "second child did not complete before member release"
        if require_overlap and not (replace_child or dual_cut or edit_reader):
            assert completed, f"{observer} did not complete before member release"
        if file_reader:
            want_overlap = second_file == "overlap"
            assert file_completed == want_overlap, "wrong admission for the second file"
            print(f"second file: read {'completed during stall' if file_completed else 'blocked until release'}")
        if expect_wait:
            assert not completed, "cold read did not wait for the barrier"
        if replace_child and (not offset or sparse or short_read or sibling_writer or other_reader or second_handle):
            assert not completed, "a rewritten reader must not use its withdrawn view"
        if directory_sync == "dirty":
            assert not completed, "a dirty directory commit must withdraw the view"
        if edit_reader:
            assert not completed, "an edited or refused reader must not use its withdrawn view"
        verify_reader = (directory_sync or file_sync or replace_child or catalog_mode or punch_mode
                         or second_file or sparse or short_read or second_handle or primary_reader or writer_manifest
                         or reader_manifest or overwrite_admission or view_policy)
        if placement or append_writer or verify_reader:
            owner = mount("verify-reopen", env)
            wait_ready(owner)
            verify_writer()
            if blocker:
                assert blocker_path.read_bytes() == UPDATE
            if placement:
                assert second_path.read_bytes() == PLACEMENT["write-B"]
            if verify_reader:
                expected_read = readable[:offset] + UPDATE if replace_child else readable
                if overwrite_admission in APPEND_ADMISSION and not pressure:
                    if overwrite_admission in BUFFERED_APPEND:
                        expected_read += first_append(overwrite_admission)
                    expected_read += APPEND_ADMISSION[overwrite_admission]
                    if append_conflict:
                        expected_read += UPDATE
                elif overwrite_admission in OVERWRITE_ADMISSION:
                    if overwrite_admission in BUFFERED_OVERWRITE:
                        start, first = first_overwrite(overwrite_admission, offset)
                        expected_read = expected_read[:start] + first + expected_read[start + len(first):]
                    patch = OVERWRITE_ADMISSION[overwrite_admission]
                    untouched = expected_read[:offset].ljust(offset, b"\0")
                    expected_read = untouched + patch + expected_read[offset + len(patch):]
                if overwrite_admission in SHRINK:
                    cut = resize_size(overwrite_admission, offset)
                    expected_read = readable[:cut]
                    if overwrite_admission in BUFFERED_SHRINK:
                        expected_read = readable[:offset] + UPDATE[:CHUNK] + readable[offset + CHUNK:cut]
                if overwrite_admission in GROW:
                    expected_read = readable.ljust(offset + GROW[overwrite_admission], b"\0")
                if overwrite_admission in ALLOCATE:
                    if overwrite_admission not in KEEP_SIZE_ALLOCATE:
                        expected_read = readable.ljust(offset + 2 * CHUNK, b"\0")
                    assert second_path.stat().st_blocks == original_blocks + CHUNK // 512
                if overwrite_admission == "seek-data-buffered":
                    start = offset + CHUNK
                    expected_read = readable[:start] + UPDATE[:4096] + readable[start + 4096:]
                if overwrite_admission in PUNCH_ADMISSION:
                    if overwrite_admission == PUNCH_SHORT_TAIL_BUFFERED:
                        patch_offset = offset - 4096
                        readable = readable[:patch_offset] + FIRST_OVERWRITE + readable[patch_offset + len(FIRST_OVERWRITE):]
                    delta, length = PUNCH_ADMISSION[overwrite_admission]
                    start = offset + delta
                    length = min(length, max(0, len(readable) - start))
                    expected_read = readable[:start] + bytes(length) + readable[start + length:]
                    if overwrite_admission in PUNCH_PAIR_HOLES:
                        hole = offset + PUNCH_PAIR_HOLES[overwrite_admission]
                        already_sparse = min(start + length, hole + CHUNK) - max(start, hole)
                        assert second_path.stat().st_blocks == original_blocks - (length - already_sparse) // 512
                        with second_path.open("rb") as f:
                            # SEEK uses materialized chunks; a rewritten partial
                            # edge is still data for its entire chunk.
                            first_hole = min(offset + CHUNK, hole)
                            first_data = max(offset + 2 * CHUNK, hole + CHUNK)
                            assert os.lseek(f.fileno(), first_hole - 1, os.SEEK_HOLE) == first_hole
                            assert os.lseek(f.fileno(), first_hole, os.SEEK_DATA) == first_data
                    if overwrite_admission == PUNCH_CONFLICT:
                        # Linux serializes the competing write after fallocate.
                        expected_read = readable[:offset] + UPDATE[:CHUNK] + readable[offset + CHUNK:]
                if overwrite_admission in ZERO_RANGE_ADMISSION:
                    delta, length = ZERO_RANGE_ADMISSION[overwrite_admission]
                    start = offset + delta
                    end = start + length
                    if overwrite_admission in ZERO_RANGE_GROWTH:
                        gap = max(0, start - len(readable))
                        expected_read = readable[:start] + bytes(gap + length)
                    else:
                        visible_end = min(end, len(readable))
                        visible_length = max(0, visible_end - start)
                        expected_read = readable[:start] + bytes(visible_length) + readable[visible_end:]
                    # Charge only previously unallocated bytes. Replacing
                    # data with an unwritten reservation keeps its charge.
                    new_reservation = max(0, end - max(start, len(readable)))
                    if overwrite_admission in ZERO_RANGE_HOLES:
                        hole = offset + ZERO_RANGE_HOLES[overwrite_admission]
                        new_reservation += min(end, hole + CHUNK) - max(start, hole)
                    assert new_reservation % 512 == 0
                    actual = second_path.stat()
                    assert actual.st_size == len(expected_read), (actual.st_size, len(expected_read))
                    expected_blocks = original_blocks + new_reservation // 512
                    assert actual.st_blocks == expected_blocks, (actual.st_blocks, expected_blocks)
                if edit_reader and not zero_refused:
                    expected_read = readable[:offset] + HOLE
                if zero_refused:
                    with second_path.open("rb") as f:
                        assert f.read(len(readable)) == readable
                        assert os.lseek(f.fileno(), len(readable) - 1, os.SEEK_HOLE) == len(readable)
                        assert os.fstat(f.fileno()).st_size == 512 << 20
                        assert os.fstat(f.fileno()).st_blocks == original_blocks
                else:
                    assert second_path.read_bytes() == expected_read
                    if zero_reader:
                        assert second_path.stat().st_blocks == original_blocks + CHUNK // 512
                if overwrite_admission == "punch-aligned":
                    with second_path.open("rb") as f:
                        assert os.lseek(f.fileno(), offset - 1, os.SEEK_HOLE) == offset
                        assert os.lseek(f.fileno(), offset, os.SEEK_DATA) == offset + CHUNK
                if overwrite_admission in ("punch-past-eof", PUNCH_CLIPPED_EDGE,
                                           PUNCH_SHORT_TAIL, PUNCH_SHORT_TAIL_WHOLE):
                    with second_path.open("rb") as f:
                        boundary = offset + 7 * CHUNK
                        assert os.lseek(f.fileno(), boundary - 1, os.SEEK_HOLE) == boundary
                if overwrite_admission in ("grow-aligned", *GROW_ALIGNED_ROWS, *GROW_SECOND_MANIFEST, GROW_COLD_SEAL):
                    with second_path.open("rb") as f:
                        assert os.lseek(f.fileno(), len(readable) - 1, os.SEEK_HOLE) == len(readable)
                        try:
                            os.lseek(f.fileno(), len(readable), os.SEEK_DATA)
                        except OSError as error:
                            assert error.errno == errno.ENXIO
                        else:
                            raise AssertionError("aligned extension unexpectedly materialized data")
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
                if second_child and (punch_mode == "reader" or second_file):
                    assert (other_dir / "readable").read_bytes() == PREFIX + SECOND_PAYLOAD
                if second_file:
                    assert (read_dir / "second-file").read_bytes() == PREFIX + SECOND_FILE
                if directory_sync == "dirty":
                    assert (write_dir / "pending").is_dir()
            export()
            print("exact state after reopen")
    finally:
        os.close(gate)
        if sync_gate is not None:
            os.close(sync_gate)
        for process in (*pending_status, file_reader, other_reader, reader, writer, blocker, competing_append, owner):
            if process and process.poll() is None:
                process.kill()
                process.wait(timeout=10)
        unmount_remaining()
        mnt.rmdir()
        for path in row.iterdir():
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
        parser.add_argument("--mirror", action="store_true", help="hold the peer manifest of a positioned overwrite")
        parser.add_argument("--read-first", action="store_true", help="stall the payload read, not the write barrier")
        parser.add_argument("--reader-manifest", action="store_true",
                            help="hold the writable reader's manifest instead of its payload")
        parser.add_argument("--overwrite-admission",
                            choices=(*OVERWRITE_ADMISSION, *APPEND_ADMISSION, *RESIZE, *PUNCH_ADMISSION,
                                     *ZERO_RANGE_ADMISSION, *ALLOCATE, *SPARSE_SEEK),
                            help="hold a mutation at its manifest or retained tail read")
        parser.add_argument("--writer-manifest", choices=("first", "second"),
                            help="hold the root writer's predecessor manifest and a sibling's member sync")
        parser.add_argument("--replace-child-before-write", action="store_true", help="rewrite the opened child inode before stalling the writer")
        parser.add_argument("--nonzero-offset", action="store_true",
                            help="read a distinct range at 1 MiB, which cannot use the plan parked at open")
        parser.add_argument("--active-worker-limit", type=int, choices=(0, 2),
                            help="verify contention and release on a write during a held child read")
        parser.add_argument("--sibling-writer", action="store_true",
                            help="use a separate attached mount for the writer")
        parser.add_argument("--status-during-barrier", choices=("blocked", "busy"),
                            help="check live status while the mounted writer still holds the member")
        parser.add_argument("--catalog-during-barrier", choices=("blocked", "busy", "ready", "published"),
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
        parser.add_argument("--zero-reader", choices=("reserve", "enospc"),
                            help="zero the opened reader's range, or refuse a reservation that cannot fit")
        parser.add_argument("--expect-wait", action="store_true", help="require the baseline cold read to wait")
        parser.add_argument("--view-policy", choices=("admit", "deny"),
                            help="verify the host RAM policy and its effect on child read overlap")
        parser.add_argument("--old-manifest-reads", type=int, choices=(2, 3),
                            help="require this many reads at the old manifest's exact member offset")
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
        args = parser.parse_args()
        if args.zero_reader:
            if args.punch or not args.second_file or (args.zero_reader == "enospc" and args.second_file != "serial"):
                parser.error("--zero-reader requires --second-file (serial for enospc) and excludes --punch")
            args.punch = "reader"
        if (args.old_manifest_reads is not None) != (args.overwrite_admission in COUNTED_MANIFEST):
            parser.error("--old-manifest-reads is required only for " + ", ".join(COUNTED_MANIFEST))
        if args.overwrite_admission == "append-enospc" and (args.primary_reader or not args.require_overlap):
            parser.error("append-enospc requires an attached append with --require-overlap")
        if args.overwrite_admission == SHRINK_OWNER_LOSS and not args.require_overlap:
            parser.error("shrink-cold-owner-loss requires --require-overlap")
        if args.overwrite_admission == PUNCH_CONFLICT and not args.expect_wait:
            parser.error("punch-conflicting-rewrite requires --expect-wait")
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
        if args.writer_manifest and (args.mode != "child" or not args.nonzero_offset
                                     or not (args.require_overlap or args.expect_wait) or any((
                args.read_first, args.replace_child_before_write, args.active_worker_limit is not None,
                args.sibling_writer, args.status_during_barrier, args.catalog_during_barrier, args.observe_capacity,
                args.second_child, args.second_file, args.append_writer, args.directory_sync, args.file_sync,
                args.punch, args.placement, args.sparse, args.short_read, args.second_handle, args.primary_reader))):
            parser.error("--writer-manifest requires child --nonzero-offset with --require-overlap or --expect-wait")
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
            if args.punch == "reader":
                if args.second_child or not args.expect_wait or (args.primary_reader != args.sibling_writer):
                    parser.error("--second-file with --punch reader requires --expect-wait; use both or neither primary-reader and sibling-writer")
            elif args.primary_reader:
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
                           or (args.punch == "reader" and not args.second_file
                               and (not args.second_child or args.sibling_writer))):
            parser.error("--punch requires child --nonzero-offset: writer with --sibling-writer, reader with --second-child or --second-file")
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
        if args.expect_wait and (not (args.file_sync or args.punch or args.sparse or args.short_read
                                     or args.second_handle or args.primary_reader or args.writer_manifest
                                     or args.reader_manifest or args.overwrite_admission or args.view_policy == "deny")
                                 or args.require_overlap):
            parser.error("--expect-wait needs a refusal control and cannot be combined with --require-overlap")
        if args.replace_child_before_write and (args.mode != "child" or args.read_first
                                               or (args.require_overlap and not args.second_child)):
            parser.error("--replace-child-before-write requires child write-first; --require-overlap then requires --second-child")
        if args.view_policy and (args.mode != "child" or args.read_first or args.primary_reader):
            parser.error("--view-policy requires an attached child read during a held writer")
        if args.mirror and args.overwrite_admission not in ("overwrite-admission", *BUFFERED_OVERWRITE,
                                                          "overwrite-eof", "overwrite-eof-crossing-tail",
                                                          "overwrite-eof-earlier-chunk", "overwrite-eof-gap", "overwrite-eof-gap-crossing",
                                                          "overwrite-eof-gap-new-chunk", *SYNC_OVERWRITE,
                                                          *MIRROR_APPEND_CASES, *MIRROR_RANGE_EDITS, *SPARSE_SEEK,
                                                          *MIRROR_SHRINK):
            parser.error("--mirror requires a supported overwrite, sync, append, range-edit, sparse seek or shrink case")
        if args.overwrite_admission == "append-mirror-conflict" and not (args.mirror and args.require_overlap):
            parser.error("append-mirror-conflict requires --mirror and --require-overlap")
        if args.overwrite_admission in SYNC_OVERWRITE and not args.mirror:
            parser.error("staged overwrite sync requires --mirror")
        scenario(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode,
                 args.require_overlap, args.read_first, args.replace_child_before_write,
                 args.active_worker_limit,
                 len(PREFIX) + (CHUNK // 2 if args.short_read == "crossing" else 0) if args.nonzero_offset else 0,
                 args.status_during_barrier, args.sibling_writer, args.observe_capacity,
                 args.second_child, args.append_writer, args.directory_sync, args.file_sync, args.expect_wait,
                 args.catalog_during_barrier,
                 {"reserve": "zero-reader", "enospc": "zero-refuse"}.get(args.zero_reader, args.punch),
                 args.second_file, args.placement, args.sparse,
                 args.short_read, args.second_handle, args.primary_reader, args.writer_manifest,
                 args.reader_manifest, args.overwrite_admission, args.old_manifest_reads, args.view_policy, args.mirror)
