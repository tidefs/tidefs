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

from run import COPIES, DATA, FRAME, GRAIN, KEY, pread, until, word

STEPS = 192
WARM = 8
ARMS = ("arena", "stock", "zfs", "zfs-sync")
LIVE_ARMS = {
    "sync": ("arena", "arena-live", "zfs", "zfs-sync"),
    "close-sync": ("arena", "arena-live", "zfs"),
    "dirty-close": ("arena", "arena-live", "zfs-sync"),
}
FILES = ("alpha", "beta")
GRANULES = 32
SIZE = DATA + GRANULES * GRAIN + 256 * 1024
HEADROOM_WARM = 32
HEADROOM = (GRANULES - 2 * len(FILES)) * GRAIN
HEADROOM_TOLERANCE = 2 * GRAIN
FILL_LIMIT = 40 << 20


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


def timed(target, clients, workload="sync", warm=WARM, before_timing=None):
    first = []
    prepared = threading.Barrier(clients + 1, timeout=30)
    start = threading.Barrier(clients + 1, action=lambda: first.append(time.monotonic_ns()), timeout=120)

    def client(index):
        path = target / FILES[index]
        keep_open = workload == "sync"
        fd = os.open(path, os.O_RDWR) if keep_open else None
        try:
            with mmap.mmap(-1, GRAIN) as buf:
                rows = []
                inputs = [body(index, step) for step in range(-warm, STEPS)]
                for step, data in enumerate(inputs, -warm):
                    buf[:] = data
                    if step == 0:
                        prepared.wait()
                        start.wait()
                    before = time.monotonic_ns()
                    stage = "open"
                    output = fd
                    try:
                        if not keep_open:
                            output = os.open(path, os.O_RDWR)
                        stage = "pwrite"
                        write_begin = time.monotonic_ns()
                        assert os.pwrite(output, buf, 0) == GRAIN
                        written = time.monotonic_ns()
                        stage = "fsync"
                        if workload != "dirty-close":
                            os.fsync(output)
                        synced = time.monotonic_ns()
                        stage = "close"
                        if not keep_open:
                            close_fd, output = output, None
                            os.close(close_fd)
                        done = time.monotonic_ns()
                    except OSError as error:
                        raise RuntimeError(f"client {index} step {step} {stage}: {error}") from error
                    finally:
                        if not keep_open and output is not None:
                            os.close(output)
                    if step >= 0:
                        rows.append((done - before, written - write_begin, 0 if workload == "dirty-close" else synced - written,
                                     0 if keep_open else done - synced))
                return rows, done
        finally:
            if keep_open:
                os.close(fd)

    with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as threads:
        workers = [threads.submit(client, i) for i in range(clients)]
        try:
            prepared.wait()
            if before_timing is not None:
                before_timing()
            start.wait()
            results = [worker.result(timeout=90) for worker in workers]
        finally:
            prepared.abort()
            start.abort()
    end = max(done for _, done in results)
    columns = list(zip(*(row for rows, _ in results for row in rows)))
    seconds = (end - first[0]) / 1e9
    return dict(seconds=round(seconds, 6), mib_s=round(clients * STEPS * GRAIN / (1 << 20) / seconds, 5),
                p95_ms=metrics(columns[0]), pwrite_p95_ms=metrics(columns[1]), fsync_p95_ms=metrics(columns[2]),
                close_p95_ms=metrics(columns[3]), writes=clients * STEPS), (first[0], end)


def arena_use(member, *, births=None):
    # The disposable comparison uses at most 32 data slots. Count ranges in
    # its single physical leaf; refuse a new layout rather than guess.
    copies = [pread(member, offset, FRAME) for offset in COPIES]
    assert copies[0] == copies[1] == copies[2] and copies[0][:8] == b"TIDERNG1"
    root = pread(member, (1 << 20) + word(copies[0], 48) * FRAME, FRAME)
    assert root[64:72] == b"TIDAROT1" and word(root, 64 + 56) == GRANULES
    at = word(root, 64 + 160 + 2 * 64)
    page = pread(member, (1 << 20) + at * FRAME, FRAME)
    assert page[64:70] == bytes((1, 0, 2, 0, 0, 0))
    rows = int.from_bytes(page[70:72], "little")
    assert rows == GRANULES
    retained_at = word(root, 64 + 160 + 4 * 64)
    retained = pread(member, (1 << 20) + retained_at * FRAME, FRAME)
    assert retained[64:72] == bytes((1, 0, 5, 0, 0, 0, 1, 0))
    generation = word(copies[0], 40)
    retained_generation = word(retained, 128 + 8)
    assert 0 < retained_generation < generation
    usage = [0, 0, 0]
    pinned = 0
    for grain in range(rows):
        at = 128 + grain * 48
        assert word(page, at) == grain
        state = word(page, at + 8)
        assert state in (0, 1, 2)
        usage[state] += GRAIN
        if births is not None and state != 0:
            births[grain] = word(page, at + 16), word(page, at + 24)
        if state == 2:
            introduced, death = word(page, at + 32), word(page, at + 40)
            assert 0 < introduced < death <= generation
            if introduced <= retained_generation < death:
                pinned += GRAIN
    free, live, retired = usage
    # Census at quiescent boundaries: client calls and their read pins have
    # drained. Retireable bytes still need a separate or folded selection.
    reclaimable = retired - pinned
    assert live == len(FILES) * GRAIN
    return dict(generation=generation, capacity_bytes=GRANULES * GRAIN,
                live_bytes=live, retired_bytes=retired, free_bytes=free,
                retained_retirement_bytes=pinned, reclaimable_bytes=reclaimable,
                effective_headroom=free + reclaimable)


def zfs_use(name):
    pool_size, pool_alloc, pool_free = map(int, command(
        "zpool", "list", "-Hp", "-o", "size,alloc,free", name).split())
    used, available, referenced = map(int, command(
        "zfs", "list", "-Hp", "-o", "used,avail,refer", name).split())
    return dict(pool_size=pool_size, pool_alloc=pool_alloc, pool_free=pool_free,
                dataset_used=used, dataset_available=available, dataset_referenced=referenced)


def check_headroom(amount):
    assert abs(amount - HEADROOM) <= HEADROOM_TOLERANCE, f"usable headroom {amount} exceeds tolerance"


def fill_zfs_headroom(name, pad):
    # Allocate real data, instead of using a quota to mimic the effect.
    # Hash the exact streamed bytes; verify the entire file after reimport.
    digest = hashlib.sha256()
    written = 0
    command("zpool", "sync", name)
    with pad.open("xb", buffering=0) as fill:
        for _ in range(8):
            available = zfs_use(name)["dataset_available"]
            if available <= HEADROOM + HEADROOM_TOLERANCE:
                check_headroom(available)
                break
            # Leave one grain above the target to absorb padding metadata.
            amount = (available - HEADROOM - GRAIN) // GRAIN * GRAIN
            assert amount > 0 and written + amount <= FILL_LIMIT
            for position in range(written, written + amount, GRAIN):
                record = hashlib.shake_256(f"headroom-pad:{position}".encode()).digest(GRAIN)
                assert fill.write(record) == GRAIN
                digest.update(record)
            written += amount
            os.fsync(fill.fileno())
            command("zpool", "sync", name)
        else:
            raise RuntimeError("could not establish measured OpenZFS headroom in eight passes")
    assert written and pad.stat().st_size == written
    return written, digest.hexdigest()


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


def run_arm(root, binaries, stock, kind, clients, round_no, disk, trace=None, workload="sync", headroom=False):
    arena = kind in ("arena", "arena-live")
    target, member = root / "mount", root / "member"
    target.mkdir()
    suffix = secrets.token_hex(4)
    name = f"arena-qa-{suffix}" if arena else f"tfovr{suffix}"
    ids = tuple(secrets.token_hex(16) for _ in range(3))
    locks, sockets = root / "locks", root / "sockets"
    for path in (locks, sockets):
        path.mkdir(mode=0o700)
    env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(GRAIN))
    workers = []
    owner = None
    zfs_created = False
    log = (root / "owner.log").open("w+b")

    barrier_log = root / "barriers.bin"

    def launch(*args, data=None, proc_env=None, title=None):
        executable = args[0] if title else None
        if title:
            args = (title, *args[1:])
        p = sp.Popen(args, executable=executable, env=proc_env if proc_env is not None else env, stdin=sp.PIPE if data is not None else sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        if data is not None:
            with p.stdin:
                p.stdin.write(data)
        return p

    def attach(trace_owner=False):
        nonlocal owner
        if arena:
            options = dict(env)
            if kind == "arena-live":
                options["TIDEFS_ARENA_QA_LIVE_WRITE"] = "1"
            if trace_owner:
                options.update(LD_PRELOAD=str(trace), TIDEFS_ARENA_BARRIER_LOG=str(barrier_log))
            owner = launch(binaries / "tidefs-arena-mount", member, target, locks, sockets, name, *ids,
                           data=KEY, proc_env=options, title=f"tidefsd {name}")
        else:
            owner = launch(stock, "pool", "import", name, "--foreground", "--mountpoint", target,
                           "-o", "noatime", "--devices", member)
        until(lambda: mounted(target) or owner.poll() is not None, f"{kind} mount")
        assert owner.poll() is None

    def detach():
        nonlocal owner
        if arena:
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
        if arena:
            command(binaries / "tidefs-arena-seed", member, name, *ids, str(GRANULES), data=KEY)
        with member.open("r+b" if arena else "x+b") as f:
            os.posix_fallocate(f.fileno(), 0, SIZE)
            os.fsync(f.fileno())
        stat = member.stat()
        assert stat.st_size == SIZE and stat.st_blocks * 512 >= SIZE
        if arena:
            for lane in ("read", "write"):
                workers.append(launch(binaries / "tidefs-arena-host", lane, sockets, locks, "3", "2"))
                until((sockets / f"arena-{lane}.sock").is_socket, f"{lane} socket")
            attach(trace_owner=trace is not None)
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
        if not arena:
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

        initial_use = arena_use(member) if arena else zfs_use(name) if zfs_created else None
        before = disk_stat()
        timing_use, pad, pad_size, pad_digest = None, target / "headroom-pad", 0, None
        initial_births = {}

        def start_headroom_measurement():
            nonlocal before, timing_use, pad_size, pad_digest
            if arena:
                timing_use = arena_use(member, births=initial_births)
                check_headroom(timing_use["effective_headroom"])
                assert timing_use["retained_retirement_bytes"] == clients * GRAIN
                assert timing_use["free_bytes"] == 2 * GRAIN
            else:
                if kind == "zfs-roomy":
                    # Observe the same drained boundary as the filled arm.
                    command("zpool", "sync", name)
                else:
                    pad_size, pad_digest = fill_zfs_headroom(name, pad)
                timing_use = zfs_use(name)
                if kind == "zfs-roomy":
                    assert timing_use["dataset_available"] >= 8 * HEADROOM
                else:
                    check_headroom(timing_use["dataset_available"])
            before = disk_stat()

        row, window = timed(target, clients, workload, warm=HEADROOM_WARM if headroom else WARM,
                            before_timing=start_headroom_measurement if headroom else None)
        after = disk_stat()
        if arena:
            final_births = {}
            final_use = arena_use(member, births=final_births if headroom else None)
            if headroom:
                check_headroom(final_use["effective_headroom"])
                assert final_use["retained_retirement_bytes"] == clients * GRAIN
                reused = sum(final_births[g] > initial_births[g] for g in final_births.keys() & initial_births.keys())
                assert reused > 0
                row.update(reused_grains=reused, publications=final_use["generation"] - timing_use["generation"])
                assert row["publications"] >= clients * STEPS
            assert initial_use["retired_bytes"] == 0
            assert initial_use["free_bytes"] == (GRANULES - len(FILES)) * GRAIN
            row["publications_with_warmup"] = final_use["generation"] - initial_use["generation"]
            assert row["publications_with_warmup"] >= clients * ((HEADROOM_WARM if headroom else WARM) + STEPS)
        elif zfs_created:
            # Dirty close uses sync=always. Force normal TXG drain for the
            # usage census outside the timing and device-counter windows.
            command("zpool", "sync", name)
            final_use = zfs_use(name)
            if headroom:
                if kind == "zfs-roomy":
                    assert final_use["dataset_available"] >= 8 * HEADROOM
                else:
                    check_headroom(final_use["dataset_available"])
                row["pad_bytes"] = pad_size
        else:
            final_use = None
        row.update(occupancy_start=timing_use if headroom else initial_use, occupancy_end=final_use)
        if trace is not None:
            row["barriers"] = split_barriers(barrier_log, window)
            assert row["barriers"]["overwrite"]["count"] == clients * STEPS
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
        if pad_digest is not None:
            with pad.open("rb") as fill:
                assert hashlib.file_digest(fill, "sha256").hexdigest() == pad_digest
        retained = root / "retained"
        if zfs_created:
            # The .zfs automount is not available in the private namespace.
            # An explicitly mounted clone reads the same snapshot closure.
            retained.mkdir()
            command("zfs", "clone", "-o", f"mountpoint={retained}", "-o", "readonly=on",
                    f"{name}@retained", f"{name}/verify")
            assert mounted(retained)
        for index, file in enumerate(FILES):
            if arena:
                assert pread(member, DATA + index * GRAIN, GRAIN) == expected[index]
            elif kind == "stock":
                assert command(stock, "snapshot", "extract", f"{name}@retained", file, env=env) == expected[index]
            else:
                verify(retained / file, expected[index])
        if zfs_created:
            command("zfs", "destroy", f"{name}/verify")
            assert not mounted(retained)
        if arena:
            copies = [pread(member, offset, FRAME) for offset in COPIES]
            assert copies[0] == copies[1] == copies[2]
            row["selected_generation"] = word(copies[0], 40)
        elif zfs_created:
            row["zfs_alloc"] = int(command("zpool", "list", "-Hp", "-o", "alloc", name))
        detach()
        event(arm=kind, workload=workload, clients=clients, round=round_no, result="ok", sectors=after[6] - before[6],
              flushes=after[15] - before[15], **row)
        return row
    except Exception as error:
        log.seek(0, 2)
        log.seek(max(0, log.tell() - 1500))
        event(arm=kind, workload=workload, clients=clients, round=round_no, result="failed", error=str(error),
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
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--trace-barriers", type=pathlib.Path,
                        help="run only the diagnostic Arena arms with this interposer")
    modes.add_argument("--compare-live-write", action="store_true",
                        help="compare ordinary arena WRITE replies through sync and close")
    modes.add_argument("--compare-headroom", action="store_true", help="compare steady overwrite with matched data headroom")
    modes.add_argument("--compare-zfs-fill", action="store_true", help="compare filled and roomy OpenZFS standard")
    args = parser.parse_args()
    headroom = args.compare_headroom or args.compare_zfs_fill
    scratch = args.scratch.resolve(strict=True)
    if (os.geteuid() != 0 or os.uname().nodename != args.disposable_host or not mounted(scratch)
            or os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt")):
        parser.error("requires the named disposable host, a private mount namespace, and its scratch mount")
    disk_id = command("findmnt", "-rn", "-M", scratch, "-o", "MAJ:MIN").decode().strip()
    disk = pathlib.Path("/sys/dev/block") / disk_id / "stat"
    if not disk.exists() or command("findmnt", "-rn", "-M", scratch, "-o", "FSTYPE").strip() != b"ext4":
        parser.error("requires the dedicated ext4 scratch device")
    event(member_bytes=SIZE, warmups=HEADROOM_WARM if headroom else WARM, steps=STEPS,
          headroom_target=HEADROOM if headroom else None, zfs=command("zfs", "version").decode().splitlines(),
          kernel=os.uname().release, cpus=len(os.sched_getaffinity(0)),
          binaries={p.name: command("sha256sum", p).decode().split()[0]
                    for p in (args.stock, *(args.bin_dir / f"tidefs-arena-{name}" for name in ("host", "mount", "seed")))})
    workloads = LIVE_ARMS if args.compare_live_write else {"sync": ("arena",) if args.trace_barriers else ARMS}
    if args.compare_headroom:
        workloads = {"sync": LIVE_ARMS["sync"]}
    if args.compare_zfs_fill:
        workloads = {"sync": ("zfs", "zfs-roomy")}
    complete = True
    for workload, arms in workloads.items():
        for clients in (1, 2):
            rows = {kind: [] for kind in arms}
            for idx in range(3):
                for kind in arms[idx:] + arms[:idx]:
                    with tempfile.TemporaryDirectory(prefix="overwrite-", dir=scratch) as root:
                        result = run_arm(pathlib.Path(root), args.bin_dir, args.stock, kind, clients, idx + 1, disk,
                                         trace=args.trace_barriers, workload=workload, headroom=headroom)
                        if result is not None:
                            rows[kind].append(result)
            for kind, samples in rows.items():
                if len(samples) == 3:
                    event(arm=kind, workload=workload, clients=clients, result="median",
                          **{field: statistics.median(row[field] for row in samples) for field in
                             ("mib_s", "p95_ms", "pwrite_p95_ms", "fsync_p95_ms", "close_p95_ms", "reopen_read_ms")})
                else:
                    complete = False
                    event(arm=kind, workload=workload, clients=clients, result="incomplete", successful=len(samples))
    if (args.compare_live_write or headroom) and not complete:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
