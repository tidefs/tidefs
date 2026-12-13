#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the predeclared overwrite comparison on a dedicated Linux guest."""

import argparse
import concurrent.futures
import hashlib
import json
import math
import mmap
import os
import pathlib
import secrets
import statistics
import struct
import subprocess as sp
import tempfile
import threading
import time

from phases import phases
from run import COPIES, DATA, FRAME, GRAIN, KEY, pread, until, word

STEPS = 192
WARM = 8
ARMS = ("arena", "stock", "zfs", "zfs-sync")
FILES = ("alpha", "beta")
GRANULES = 32
SIZE = DATA + GRANULES * GRAIN + 256 * 1024


def command(*args, env=None, data=None):
    p = sp.run(args, env=env, input=data, capture_output=True, timeout=30)
    if p.returncode:
        raise RuntimeError(f"{args}: {p.returncode}: {p.stderr.decode(errors='replace')}")
    return p.stdout


def event(**row):
    print(json.dumps(row, sort_keys=True), flush=True)


def mounted(path):
    # stat/is_mount is unreliable after the FUSE service dies. Only
    # inspect our own namespace; the harness's paths contain no spaces.
    return any(line.split()[4] == str(path) for line in pathlib.Path("/proc/self/mountinfo").read_text().splitlines())


def body(client, step):
    return hashlib.shake_256(f"overwrite:{client}:{step}".encode()).digest(GRAIN)


def verify(path, expected):
    assert pread(path, 0, GRAIN + 1) == expected, path


def metrics(rows):
    ordered = sorted(rows)
    return round(ordered[math.ceil(0.95 * len(ordered)) - 1] / 1e6, 5)


def timed(target, clients):
    first = []
    start = threading.Barrier(clients + 1, action=lambda: first.append(time.monotonic_ns()), timeout=10)

    def client(index):
        fd = os.open(target / FILES[index], os.O_RDWR)
        try:
            with mmap.mmap(-1, GRAIN) as buf:
                rows = []
                inputs = [body(index, step) for step in range(-WARM, STEPS)]
                for data in inputs[:WARM]:
                    buf[:] = data
                    assert os.pwrite(fd, buf, 0) == GRAIN
                    os.fsync(fd)
                start.wait()
                for step, data in enumerate(inputs[WARM:]):
                    buf[:] = data
                    before = time.monotonic_ns()
                    stage = "pwrite"
                    try:
                        assert os.pwrite(fd, buf, 0) == GRAIN
                        written = time.monotonic_ns()
                        stage = "fsync"
                        os.fsync(fd)
                        done = time.monotonic_ns()
                    except OSError as error:
                        raise RuntimeError(f"client {index} step {step} {stage}: {error}") from error
                    rows.append((done - before, written - before, done - written))
                return rows, done
        finally:
            os.close(fd)

    with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as threads:
        workers = [threads.submit(client, i) for i in range(clients)]
        start.wait()
        results = [worker.result(timeout=90) for worker in workers]
    end = max(done for _, done in results)
    columns = list(zip(*(row for rows, _ in results for row in rows)))
    seconds = (end - first[0]) / 1e9
    return dict(seconds=round(seconds, 6), mib_s=round(clients * STEPS * GRAIN / (1 << 20) / seconds, 5),
                p95_ms=metrics(columns[0]), pwrite_p95_ms=metrics(columns[1]), fsync_p95_ms=metrics(columns[2])), (first[0], end)


def split_barriers(path, window):
    records = list(struct.iter_unpack("=6Q", path.read_bytes()))
    chosen = [r for r in records if window[0] <= r[2] <= r[3] <= r[4] <= r[5] <= window[1]]
    assert chosen and len({r[0] for r in chosen}) == len(chosen)
    totals = {}
    for label, kind in (("retirement", 0), ("overwrite", 1)):
        group = [r for r in chosen if r[1] == kind]
        if not group:
            continue
        witness = sum(r[3] - r[2] for r in group)
        normal = sum(r[5] - r[4] for r in group)
        totals[label] = dict(count=len(group), witness_ms=witness / 1e6, normal_ms=normal / 1e6,
                             between_ms=sum(r[4] - r[3] for r in group) / 1e6)
    return totals


def run_arm(root, binaries, stock, kind, clients, round_no, disk, trace=None, measure_phases=False):
    target, member = root / "mount", root / "member"
    target.mkdir()
    suffix = secrets.token_hex(4)
    name = f"arena-qa-{suffix}" if kind == "arena" else f"tfovr{suffix}"
    ids = tuple(secrets.token_hex(16) for _ in range(3))
    locks, sockets = root / "locks", root / "sockets"
    for path in (locks, sockets):
        path.mkdir(mode=0o700)
    env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(GRAIN))
    workers = []
    owner = None
    zfs_created = False
    # Keep tracing off the comparison device. The guest supplies private /run.
    log = tempfile.TemporaryFile(dir="/run" if measure_phases else root)

    barrier_log = root / "barriers.bin"

    def launch(*args, data=None, proc_env=None):
        p = sp.Popen(args, env=proc_env if proc_env is not None else env, stdin=sp.PIPE if data is not None else sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        if data is not None:
            with p.stdin:
                p.stdin.write(data)
        return p

    def attach(trace_owner=False):
        nonlocal owner
        if kind == "arena":
            options = dict(env, LD_PRELOAD=str(trace), TIDEFS_ARENA_BARRIER_LOG=str(barrier_log)) if trace is not None and trace_owner else env
            if measure_phases and trace_owner:
                options = dict(options, TIDEFS_ARENA_WRITE_PHASES="1")
            owner = launch(binaries / "tidefs-arena-mount", member, target, locks, sockets, name, *ids, data=KEY, proc_env=options)
        else:
            owner = launch(stock, "pool", "import", name, "--foreground", "--mountpoint", target,
                           "-o", "noatime", "--devices", member)
        until(lambda: mounted(target) or owner.poll() is not None, f"{kind} mount")
        assert owner.poll() is None

    def detach():
        nonlocal owner
        if kind == "arena":
            command("umount", target)
        elif kind == "stock":
            command(stock, "pool", "export", name, env=env)
        else:
            command("zpool", "export", name)
        if owner is not None:
            assert owner.wait(timeout=10) == 0
            owner = None
        assert not mounted(target)

    def disk_stat():
        return [int(value) for value in disk.read_text().split()]

    try:
        if kind == "arena":
            command(binaries / "tidefs-arena-seed", member, name, *ids, str(GRANULES), data=KEY)
        with member.open("r+b" if kind == "arena" else "x+b") as f:
            os.posix_fallocate(f.fileno(), 0, SIZE)
            os.fsync(f.fileno())
        stat = member.stat()
        assert stat.st_size == SIZE and stat.st_blocks * 512 >= SIZE
        if kind == "arena":
            for lane in ("read", "write"):
                options = dict(env, TIDEFS_ARENA_WRITE_PHASES="1") if measure_phases and lane == "write" else env
                workers.append(launch(binaries / "tidefs-arena-host", lane, sockets, locks, "3", "2", proc_env=options))
                until((sockets / f"arena-{lane}.sock").is_socket, f"{lane} socket")
            attach(trace_owner=trace is not None or measure_phases)
        elif kind == "stock":
            command(stock, "pool", "create", name, "--file-devices", "--no-mount", "--devices", member, env=env)
            attach()
        else:
            sync = "always" if kind == "zfs-sync" else "standard"
            command("zpool", "create", "-o", "ashift=12", "-o", "cachefile=none", "-m", target,
                    "-O", "atime=off", "-O", "checksum=blake3", "-O", "compression=off",
                    "-O", "dedup=off", "-O", "recordsize=128K", "-O", f"sync={sync}", name, member)
            zfs_created = True
            props = command("zfs", "get", "-Hp", "-o", "property,value",
                            "atime,checksum,compression,dedup,recordsize,sync", name).decode()
            assert dict(line.split("\t") for line in props.splitlines()) == dict(atime="off", checksum="blake3",
                    compression="off", dedup="off", recordsize=str(GRAIN), sync=sync)
        mount_type = command("findmnt", "-rn", "-M", target, "-o", "FSTYPE").strip()
        assert mount_type == (b"zfs" if zfs_created else b"fuse"), mount_type
        expected = [bytes([65 + index]) * GRAIN for index in range(2)]
        if kind != "arena":
            for path, data in zip(FILES, expected):
                with (target / path).open("xb", buffering=0) as f:
                    assert f.write(data) == GRAIN
                    os.fsync(f.fileno())
            dirfd = os.open(target, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(dirfd)
            finally:
                os.close(dirfd)
            snapshot = (stock, "snapshot", "create") if kind == "stock" else ("zfs", "snapshot")
            command(*snapshot, f"{name}@retained", env=env)
        for path, data in zip(FILES, expected):
            verify(target / path, data)

        before = disk_stat()
        row, window = timed(target, clients)
        after = disk_stat()
        if trace is not None:
            row["barriers"] = split_barriers(barrier_log, window)
            assert row["barriers"]["overwrite"]["count"] == clients * STEPS
        if measure_phases:
            row["phase_us_median_p95"] = phases(log, window, STEPS)
        assert member.stat().st_size == SIZE
        detach()
        begin = time.monotonic_ns()
        if zfs_created:
            command("zpool", "import", "-d", member, "-o", "cachefile=none", name)
        else:
            attach()
        verify(target / "alpha", body(0, STEPS - 1))
        verify(target / "beta", body(1, STEPS - 1) if clients == 2 else expected[1])
        row["reopen_read_ms"] = round((time.monotonic_ns() - begin) / 1e6, 4)
        retained = root / "retained"
        if zfs_created:
            # The .zfs automount is not available in the private namespace.
            # An explicitly mounted clone reads the same snapshot closure.
            retained.mkdir()
            command("zfs", "clone", "-o", f"mountpoint={retained}", "-o", "readonly=on",
                    f"{name}@retained", f"{name}/verify")
            assert mounted(retained)
        for index, file in enumerate(FILES):
            if kind == "arena":
                assert pread(member, DATA + index * GRAIN, GRAIN) == expected[index]
            elif kind == "stock":
                assert command(stock, "snapshot", "extract", f"{name}@retained", file, env=env) == expected[index]
            else:
                verify(retained / file, expected[index])
        if zfs_created:
            command("zfs", "destroy", f"{name}/verify")
            assert not mounted(retained)
        if kind == "arena":
            copies = [pread(member, offset, FRAME) for offset in COPIES]
            assert copies[0] == copies[1] == copies[2]
            row["selected_generation"] = word(copies[0], 40)
        elif zfs_created:
            row["zfs_alloc"] = int(command("zpool", "list", "-Hp", "-o", "alloc", name))
        detach()
        event(arm=kind, clients=clients, round=round_no, result="ok", sectors=after[6] - before[6],
              flushes=after[15] - before[15], **row)
        return row
    except Exception as error:
        log.seek(0, 2)
        log.seek(max(0, log.tell() - 1500))
        event(arm=kind, clients=clients, round=round_no, result="failed", error=str(error),
              owner_log=log.read().decode(errors="replace"))
        return None
    finally:
        if zfs_created and name in command("zpool", "list", "-Ho", "name").decode().splitlines():
            command("zpool", "export", name)
        if owner is not None:
            if owner.poll() is None:
                owner.kill()
            owner.wait(timeout=10)
        if mounted(target):
            command("umount", "-l", "--no-canonicalize", target)
        for worker in workers:
            if worker.poll() is None:
                worker.kill()
            worker.wait(timeout=10)
        log.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--disposable-host", required=True)
    parser.add_argument("--scratch", required=True, type=pathlib.Path)
    parser.add_argument("--bin-dir", required=True, type=pathlib.Path)
    parser.add_argument("--stock", required=True, type=pathlib.Path)
    parser.add_argument("--trace-barriers", type=pathlib.Path,
                        help="run only the diagnostic Arena arms with this interposer")
    parser.add_argument("--single-client-phases", action="store_true", help="trace only single-client Arena arms")
    args = parser.parse_args()
    if args.single_client_phases and args.trace_barriers:
        parser.error("choose phase tracing or barrier interposition, not both")
    scratch = args.scratch.resolve(strict=True)
    if (os.geteuid() != 0 or os.uname().nodename != args.disposable_host or not mounted(scratch)
            or os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt")):
        parser.error("requires the named disposable host, a private mount namespace, and its scratch mount")
    disk_id = command("findmnt", "-rn", "-M", scratch, "-o", "MAJ:MIN").decode().strip()
    disk = pathlib.Path("/sys/dev/block") / disk_id / "stat"
    if not disk.exists() or command("findmnt", "-rn", "-M", scratch, "-o", "FSTYPE").strip() != b"ext4":
        parser.error("requires the dedicated ext4 scratch device")
    event(member_bytes=SIZE, warmups=WARM, steps=STEPS, zfs=command("zfs", "version").decode().splitlines(),
          kernel=os.uname().release, cpus=len(os.sched_getaffinity(0)),
          binaries={p.name: command("sha256sum", p).decode().split()[0]
                    for p in (args.stock, *(args.bin_dir / f"tidefs-arena-{name}" for name in ("host", "mount", "seed")))})
    arms = ("arena",) if args.trace_barriers or args.single_client_phases else ARMS
    for clients in ((1,) if args.single_client_phases else (1, 2)):
        rows = {kind: [] for kind in arms}
        for idx in range(3):
            for kind in arms[idx:] + arms[:idx]:
                with tempfile.TemporaryDirectory(prefix="overwrite-", dir=scratch) as root:
                    result = run_arm(pathlib.Path(root), args.bin_dir, args.stock, kind, clients, idx + 1, disk, trace=args.trace_barriers,
                                     measure_phases=args.single_client_phases)
                    if result is not None:
                        rows[kind].append(result)
        for kind, samples in rows.items():
            if len(samples) == 3:
                event(arm=kind, clients=clients, result="median", **{field: statistics.median(row[field] for row in samples)
                      for field in ("mib_s", "p95_ms", "pwrite_p95_ms", "fsync_p95_ms", "reopen_read_ms")})
            else:
                event(arm=kind, clients=clients, result="incomplete", successful=len(samples))


if __name__ == "__main__":
    main()
