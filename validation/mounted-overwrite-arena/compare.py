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
CAPACITY_GRIDS = (32, 64, 256)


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


def body(client, step, size=GRAIN):
    return hashlib.shake_256(f"overwrite:{client}:{step}".encode()).digest(size)


def verify(path, expected):
    for offset in range(0, len(expected), GRAIN):
        assert pread(path, offset, GRAIN) == expected[offset:offset + GRAIN], path
    assert pread(path, len(expected), 1) == b"", path


def metrics(rows):
    ordered = sorted(rows)
    return round(ordered[math.ceil(0.95 * len(ordered)) - 1] / 1e6, 5)


def timed(target, clients, workload="sync", warm=WARM, before_timing=None, sizes=None):
    sizes = sizes if sizes is not None else (GRAIN,) * clients
    first = []
    client_errors = []
    prepared = threading.Barrier(clients + 1, timeout=30)
    start = threading.Barrier(clients + 1, action=lambda: first.append(time.monotonic_ns()), timeout=120)

    def write_loop(index):
        size = sizes[index]
        path = target / FILES[index]
        keep_open = workload == "sync"
        fd = os.open(path, os.O_RDWR) if keep_open else None
        try:
            with mmap.mmap(-1, size) as buf:
                rows = []
                inputs = [body(index, step, size) for step in range(-warm, STEPS)]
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
                        assert os.pwrite(output, buf, 0) == size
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

    def client(index):
        try:
            return write_loop(index)
        except threading.BrokenBarrierError:
            raise
        except Exception as error:
            client_errors.append(error)
            prepared.abort()
            start.abort()
            raise

    with concurrent.futures.ThreadPoolExecutor(max_workers=clients) as threads:
        workers = [threads.submit(client, i) for i in range(clients)]
        try:
            prepared.wait()
            if before_timing is not None:
                before_timing()
            start.wait()
            results = [worker.result(timeout=90) for worker in workers]
        except threading.BrokenBarrierError:
            if client_errors:
                raise client_errors[0] from None
            raise
        finally:
            prepared.abort()
            start.abort()
    end = max(done for _, done in results)
    columns = list(zip(*(row for rows, _ in results for row in rows)))
    seconds = (end - first[0]) / 1e9
    per_client = [metrics([row[0] for row in samples]) for samples, _ in results]
    return dict(client_p95_ms=per_client, seconds=round(seconds, 6), mib_s=round(STEPS * sum(sizes) / (1 << 20) / seconds, 5),
                p95_ms=metrics(columns[0]), pwrite_p95_ms=metrics(columns[1]), fsync_p95_ms=metrics(columns[2]),
                close_p95_ms=metrics(columns[3]), writes=clients * STEPS), (first[0], end)


def arena_use(member, grains=GRANULES, *, births=None, live_grains=2):
    # Diagnostic parser only. Cold arena import independently authenticates
    # the complete selected graph and its dependencies.
    copies = [pread(member, offset, FRAME) for offset in COPIES]
    assert copies[0] == copies[1] == copies[2] and copies[0][:8] == b"TIDERNG1"

    def frame(slot):
        assert 0 <= slot < 16_384
        data = pread(member, (1 << 20) + slot * FRAME, FRAME)
        assert len(data) == FRAME
        return data

    root = frame(word(copies[0], 48))
    assert root[64:72] == b"TIDAROT1" and word(root, 64 + 56) == grains
    physical = 64 + 160 + 2 * 64
    level = int.from_bytes(root[physical + 56:physical + 58], "little")
    assert level == int(grains > 32)
    pages = set()

    def rows(slot, depth):
        assert slot not in pages
        pages.add(slot)
        page = frame(slot)
        assert page[64:70] == bytes((1, 0, 2, 0, depth, 0))
        count = int.from_bytes(page[70:72], "little")
        assert 1 <= count <= 32
        for i in range(count):
            if depth:
                yield from rows(word(page, 128 + i * 120 + 64), depth - 1)
            else:
                yield page[128 + i * 48:128 + (i + 1) * 48]

    physical_rows = list(rows(word(root, physical), level))
    assert len(physical_rows) == grains
    retained_at = word(root, 64 + 160 + 4 * 64)
    retained = pread(member, (1 << 20) + retained_at * FRAME, FRAME)
    assert retained[64:72] == bytes((1, 0, 5, 0, 0, 0, 1, 0))
    generation = word(copies[0], 40)
    retained_generation = word(retained, 128 + 8)
    assert 0 < retained_generation < generation
    usage = [0, 0, 0]
    pinned = 0
    for grain, row in enumerate(physical_rows):
        assert word(row, 0) == grain
        state = word(row, 8)
        assert state in (0, 1, 2)
        usage[state] += GRAIN
        if births is not None and state != 0:
            births[grain] = word(row, 16), word(row, 24)
        if state == 2:
            introduced, death = word(row, 32), word(row, 40)
            assert 0 < introduced < death <= generation
            if introduced <= retained_generation < death:
                pinned += GRAIN
    free, live, retired = usage
    # Census at quiescent boundaries: client calls and their read pins have
    # drained. Retireable bytes still need a separate or folded selection.
    reclaimable = retired - pinned
    assert live == live_grains * GRAIN
    return dict(generation=generation, capacity_bytes=grains * GRAIN, physical_pages=len(pages),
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


def publication_phases(path, window, count):
    samples = [row for row in struct.iter_unpack("=13Q", path.read_bytes())
               if window[0] <= row[1] and row[6] <= window[1]]
    assert len(samples) == count
    assert all(b[0] == a[0] + 1 and a[6] <= b[1] for a, b in zip(samples, samples[1:]))
    columns = {}
    for gen, begin, wb, we, nb, ne, end, prior, staged, pages, body, read_ns, write_ns in samples:
        assert gen > 0 and begin <= wb <= we <= nb <= ne <= end
        assert prior > 0 and staged == pages and body == 1
        for key, value in dict(publisher=end-begin, before_witness=wb-begin, witness=we-wb,
                               between=nb-we, normal=ne-nb, converge=end-ne,
                               barriers=we-wb+ne-nb, prior_pages=prior, staged_pages=pages,
                               pread=read_ns, pwrite=write_ns).items():
            columns.setdefault(key, []).append(value)
    return {key: dict(median_ms=round(statistics.median(values) / 1e6, 5), p95_ms=metrics(values))
            if not key.endswith("_pages") else dict(min=min(values), max=max(values), median=statistics.median(values))
            for key, values in columns.items()}


def host_phases(path, window, pool, clients, whole):
    raw = path.read_bytes()
    stages = set("PHCSAWBEDRTUV")
    by_birth, publications, opportunities = {}, {}, {}
    for tag, stamp, identity, epoch, birth in struct.iter_unpack("<B7xQ16sQQ", raw):
        tag = chr(tag)
        assert tag in stages | {"G"} and identity == bytes.fromhex(pool) and epoch and birth
        row = by_birth.setdefault((epoch, birth), {})
        assert tag not in row, (epoch, birth, tag)
        row[tag] = stamp
    for key, row in by_birth.items():
        if "G" in row:
            opportunities.setdefault(row.pop("G"), []).append((key, row))
        assert row.keys() == stages, (key, set(row))
        ordered = [row[tag] for tag in "PHCSAWBEDRTUV"]
        assert ordered == sorted(ordered), (key, row)
        if window[0] <= row["P"] and row["V"] <= window[1]:
            publications.setdefault(row["U"], []).append(row)
    ready = 0
    for point, entries in opportunities.items():
        assert len(entries) == 2
        for key, row in entries:
            assert row["T"] <= point <= row["U"], (point, key, row)
        pubs = [publications.get(row["U"]) for _, row in entries]
        if all(pubs):
            assert sorted(map(len, pubs)) == [1, 2]
            # The probe publishes the complete wide alone; it only counts.
            assert point <= next(p[0]["U"] for p in pubs if len(p) == 2) <= next(p[0]["U"] for p in pubs if len(p) == 1)
            ready += 1
    results = {"ready_mixed": ready}
    for width in range(1 if clients == 2 else 2, 3):
        columns = {}
        count, overlapping = 0, 0
        for rows in publications.values():
            if len(rows) != width:
                continue
            count += 1
            assert len({r["V"] for r in rows}) == 1
            jobs = {row["S"]: row for row in rows}.values()
            assert len(jobs) == (1 if whole else width)
            if len(jobs) == 1 and width == 2:
                assert all(len({r[tag] for r in rows}) == 1 for tag in "PHCSAWDRTUV")
            lo = lambda tag: min(row[tag] for row in rows)
            hi = lambda tag: max(row[tag] for row in rows)
            overlap = max(0, lo("E") - hi("B")) if width == 2 else 0
            overlapping += overlap > 0
            phases = dict(owner_hash=sum(row["H"] - row["P"] for row in jobs),
                          owner_copy_seal=sum(row["C"] - row["H"] for row in jobs),
                          owner_connect=sum(row["S"] - row["C"] for row in jobs),
                          handoff_max=max(row["A"] - row["S"] for row in jobs),
                          worker_wait_max=max(row["W"] - row["A"] for row in jobs),
                          host_prepare_wall=lo("B") - lo("W"),
                          body_span=hi("E") - lo("B"),
                          body_sum=sum(row["E"] - row["B"] for row in rows), body_overlap=overlap,
                          reply_max=max(row["T"] - row["D"] for row in jobs),
                          posted_to_collected=hi("T") - lo("S"),
                          before_publication=lo("U") - hi("T"),
                          publisher=hi("V") - lo("U"))
            for k, v in phases.items():
                assert v >= 0
                columns.setdefault(k, []).append(v)
        assert count == STEPS, (width, count)
        results[str(width)] = dict(count=count, overlapping=overlapping,
                                   phases={k: dict(median_ms=round(statistics.median(v) / 1e6, 6), p95_ms=metrics(v))
                                           for k, v in columns.items()})
    assert len(publications) == clients * STEPS
    return results


def run_arm(root, binaries, stock, kind, clients, round_no, disk, trace=None, workload="sync", headroom=False, grains=GRANULES, capacity=False, publication=False, wide=False, mixed=False, host_trace=False):
    size = DATA + grains * GRAIN + 256 * 1024
    arena = kind in ("arena", "arena-live", "arena-wide", "arena-mixed", "arena-whole", "arena-ready-mixed")
    live_grains = 3 if wide else 2
    write_size = (2 if wide else 1) * GRAIN
    sizes = (write_size, GRAIN)[:clients]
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

    barrier_log = (pathlib.Path("/run") / f"arena-phases-{suffix}.bin" if publication or host_trace else root / "barriers.bin")
    host_log = pathlib.Path("/run") / f"arena-host-phase-{suffix}.bin"
    if host_trace:
        host_log.touch(mode=0o600, exist_ok=False)
        env["TIDEFS_ARENA_QA_HOST_TRACE"] = str(host_log)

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
            if kind in ("arena-wide", "arena-mixed", "arena-whole", "arena-ready-mixed"):
                options["TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE"] = "1"
            if kind in ("arena-mixed", "arena-whole", "arena-ready-mixed"):
                options["TIDEFS_ARENA_QA_MIXED_ADMISSION"] = "1"
            if kind in ("arena-whole", "arena-ready-mixed"):
                options["TIDEFS_ARENA_QA_WHOLE_HOST_POST"] = "1"
            if kind == "arena-ready-mixed":
                options["TIDEFS_ARENA_QA_READY_MIXED"] = "1"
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
            command(binaries / "tidefs-arena-seed", member, name, *ids, str(grains), *(["--wide-alpha"] if wide else []), data=KEY)
        with member.open("r+b" if arena else "x+b") as f:
            os.posix_fallocate(f.fileno(), 0, size)
            os.fsync(f.fileno())
        stat = member.stat()
        assert stat.st_size == size and stat.st_blocks * 512 >= size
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
        if wide:
            expected[0] += b"C" * GRAIN
        if not arena:
            for path, data in zip(FILES, expected):
                with (target / path).open("xb", buffering=0) as f:
                    assert f.write(data) == len(data)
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

        initial_use = arena_use(member, grains, live_grains=live_grains) if arena else zfs_use(name) if zfs_created else None
        before = disk_stat()
        warm = HEADROOM_WARM if headroom or capacity else WARM
        timing_use, pad, pad_size, pad_digest = None, target / "headroom-pad", 0, None
        initial_births = {}

        def start_headroom_measurement():
            nonlocal before, timing_use, pad_size, pad_digest
            if arena:
                timing_use = arena_use(member, grains, births=initial_births, live_grains=live_grains)
                if headroom:
                    check_headroom(timing_use["effective_headroom"])
                    assert timing_use["free_bytes"] == 2 * GRAIN
                assert timing_use["retained_retirement_bytes"] == sum(sizes)
            else:
                if capacity or kind == "zfs-roomy":
                    # Observe the same drained boundary as the filled arm.
                    command("zpool", "sync", name)
                else:
                    pad_size, pad_digest = fill_zfs_headroom(name, pad)
                timing_use = zfs_use(name)
                if headroom:
                    if kind == "zfs-roomy":
                        assert timing_use["dataset_available"] >= 8 * HEADROOM
                    else:
                        check_headroom(timing_use["dataset_available"])
            before = disk_stat()

        row, window = timed(target, clients, workload, warm=warm,
                            before_timing=start_headroom_measurement if headroom or capacity else None, sizes=sizes)
        after = disk_stat()
        if arena:
            final_births = {}
            final_use = arena_use(member, grains, births=final_births if headroom or capacity else None, live_grains=live_grains)
            if headroom or capacity:
                if headroom:
                    check_headroom(final_use["effective_headroom"])
                assert final_use["retained_retirement_bytes"] == sum(sizes)
                reused = sum(final_births[g] > initial_births[g] for g in final_births.keys() & initial_births.keys())
                assert reused > 0
                row.update(reused_grains=reused, publications=final_use["generation"] - timing_use["generation"])
                assert row["publications"] >= clients * STEPS
                if wide:
                    words = clients if kind in ("arena-wide", "arena-mixed", "arena-whole", "arena-ready-mixed") else clients + 1
                    if kind != "arena-ready-mixed":
                        assert row["publications"] == STEPS * words, row["publications"]
            assert initial_use["retired_bytes"] == 0
            assert initial_use["free_bytes"] == (grains - live_grains) * GRAIN
            row["publications_with_warmup"] = final_use["generation"] - initial_use["generation"]
            assert row["publications_with_warmup"] >= clients * (warm + STEPS)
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
        row.update(occupancy_start=timing_use if headroom or capacity else initial_use, occupancy_end=final_use)
        if trace is not None:
            if publication:
                row["publisher_phases"] = publication_phases(barrier_log, window, clients * STEPS)
            else:
                row["barriers"] = split_barriers(barrier_log, window)
                assert row["barriers"]["overwrite"]["count"] == clients * STEPS
        if host_trace:
            if kind == "arena-ready-mixed":
                assert row["publications"] == clients * STEPS + row["barriers"].get("retirement", {}).get("count", 0), row["publications"]
            row["host_phases"] = host_phases(host_log, window, ids[0], clients, kind in ("arena-whole", "arena-ready-mixed"))
            row["host_trace_sha256"] = hashlib.sha256(host_log.read_bytes()).hexdigest()
        assert member.stat().st_size == size
        detach()
        begin = time.monotonic_ns()
        if zfs_created:
            command("zpool", "import", "-d", member, "-o", "cachefile=none", name)
        else:
            attach()
        verify(target / "alpha", body(0, STEPS - 1, write_size))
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
                assert pread(member, DATA + index * GRAIN, GRAIN) == expected[index][:GRAIN]
                if wide and index == 0:
                    assert pread(member, DATA + 2 * GRAIN, GRAIN) == expected[index][GRAIN:]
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
        event(arm=kind, grid=grains, member_bytes=size, workload=workload, clients=clients, round=round_no, result="ok", sectors=after[6] - before[6],
              flushes=after[15] - before[15], **row)
        return row
    except Exception as error:
        log.seek(0, 2)
        log.seek(max(0, log.tell() - 1500))
        event(arm=kind, grid=grains, member_bytes=size, workload=workload, clients=clients, round=round_no, result="failed", error=str(error) or repr(error),
              selected_usage=arena_use(member, grains, live_grains=live_grains)
              if capacity and not mixed and arena and owner is not None and owner.poll() is None else None,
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
        if publication or host_trace:
            barrier_log.unlink(missing_ok=True)
        if host_trace:
            host_log.unlink(missing_ok=True)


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
    modes.add_argument("--compare-capacity", action="store_true", help="compare equal contents across member sizes")
    modes.add_argument("--trace-publication", type=pathlib.Path,
                       help="trace the selected publisher on the capacity sweep")
    modes.add_argument("--compare-wide", action="store_true", help="compare one two-grain syscall to fragmented FUSE and OpenZFS")
    modes.add_argument("--compare-mixed", action="store_true", help="compare one wide and one narrow writer sharing a Pool")
    modes.add_argument("--compare-whole", action="store_true", help="compare one host WRITE job and two jobs for the same wide request")
    modes.add_argument("--trace-host", type=pathlib.Path, help="trace owner, worker, and publisher phases for a wide WRITE")
    modes.add_argument("--trace-ready-mixed", type=pathlib.Path, help="count if a wide and narrow request are ready at an idle publisher")
    args = parser.parse_args()
    host_trace = args.trace_ready_mixed or args.trace_host
    wide = args.compare_wide or args.compare_mixed or args.compare_whole or host_trace is not None
    grids = (64, 256) if wide else CAPACITY_GRIDS
    capacity = wide or args.compare_capacity or args.trace_publication is not None
    headroom = args.compare_headroom or args.compare_zfs_fill
    scratch = args.scratch.resolve(strict=True)
    if (os.geteuid() != 0 or os.uname().nodename != args.disposable_host or not mounted(scratch)
            or os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt")):
        parser.error("requires the named disposable host, a private mount namespace, and its scratch mount")
    if (args.trace_publication or host_trace) and (command("stat", "-f", "-c", "%T", "/run").strip() != b"tmpfs"
                                   or os.stat("/run").st_dev == os.stat("/proc/1/root/run").st_dev):
        parser.error("phase traces require private tmpfs at /run")
    disk_id = command("findmnt", "-rn", "-M", scratch, "-o", "MAJ:MIN").decode().strip()
    disk = pathlib.Path("/sys/dev/block") / disk_id / "stat"
    if not disk.exists() or command("findmnt", "-rn", "-M", scratch, "-o", "FSTYPE").strip() != b"ext4":
        parser.error("requires the dedicated ext4 scratch device")
    event(member_bytes=SIZE if not capacity else None, warmups=HEADROOM_WARM if headroom or capacity else WARM, steps=STEPS,
          grids=grids if capacity else (GRANULES,),
          headroom_target=HEADROOM if headroom else None, zfs=command("zfs", "version").decode().splitlines(),
          kernel=os.uname().release, cpus=len(os.sched_getaffinity(0)),
          binaries={p.name: command("sha256sum", p).decode().split()[0]
                    for p in (args.stock, *(args.bin_dir / f"tidefs-arena-{name}" for name in ("host", "mount", "seed")))})
    workloads = LIVE_ARMS if args.compare_live_write else {"sync": ("arena",) if args.trace_barriers else ARMS}
    if args.compare_headroom:
        workloads = {"sync": LIVE_ARMS["sync"]}
    if args.compare_zfs_fill:
        workloads = {"sync": ("zfs", "zfs-roomy")}
    if args.compare_capacity:
        workloads = {"sync": ("arena", "arena-live", "zfs")}
    if args.trace_publication:
        workloads = {"sync": ("arena", "arena-live")}
    if args.compare_wide:
        workloads = {"sync": ("arena", "arena-wide", "zfs")}
    if args.compare_mixed:
        workloads = {"sync": ("arena-wide", "arena-mixed", "zfs")}
    if args.compare_whole:
        workloads = {"sync": ("arena-mixed", "arena-whole", "zfs")}
    if args.trace_host:
        workloads = {"sync": ("arena-mixed", "arena-whole")}
    if args.trace_ready_mixed:
        workloads = {"sync": ("arena-whole", "arena-ready-mixed")}
    complete = True
    for grains in grids if capacity else (GRANULES,):
        for workload, arms in workloads.items():
            for clients in (1,) if args.compare_wide else (2,) if args.compare_mixed or args.trace_ready_mixed else (1, 2):
                rows = {kind: [] for kind in arms}
                for idx in range(3):
                    order = idx % len(arms)
                    for kind in arms[order:] + arms[:order]:
                        with tempfile.TemporaryDirectory(prefix="overwrite-", dir=scratch) as root:
                            result = run_arm(pathlib.Path(root), args.bin_dir, args.stock, kind, clients, idx + 1, disk,
                                             trace=args.trace_barriers or args.trace_publication or host_trace,
                                             workload=workload, headroom=headroom, grains=grains,
                                             capacity=capacity, publication=args.trace_publication is not None,
                                             wide=wide, mixed=args.compare_mixed, host_trace=host_trace is not None)
                            if result is not None:
                                rows[kind].append(result)
                for kind, samples in rows.items():
                    if len(samples) == 3:
                        client_p95 = [statistics.median(values) for values in zip(*(row["client_p95_ms"] for row in samples))]
                        event(arm=kind, grid=grains, workload=workload, clients=clients, result="median", client_p95_ms=client_p95,
                              **{field: statistics.median(row[field] for row in samples) for field in
                                 ("mib_s", "p95_ms", "pwrite_p95_ms", "fsync_p95_ms", "close_p95_ms", "reopen_read_ms")})
                    else:
                        if not (args.compare_mixed and kind == "arena-wide"):
                            complete = False
                        event(arm=kind, grid=grains, workload=workload, clients=clients,
                              result="incomplete", successful=len(samples))
    if (args.compare_live_write or headroom or capacity) and not complete:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
