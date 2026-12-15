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
import runpy
import secrets
import statistics
import struct
import subprocess as sp
import tempfile
import threading
import time

from run import COPIES, DATA, FRAME, GRAIN, KEY, pread, until, word
write_phases = runpy.run_path(str(pathlib.Path(__file__).with_name("write-phases.py")))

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
BURST_WRITES = 8
GROUP_MODES = ("group-matched", "group-direct")
REPLACE_MODE = "replace-matched"
COMPACT_TRACE_MODES = ("trace", "phase", "closure-phase", "fold-phase", "write-phase", "pair-read-phase",
                       "admission-phase", "writeback-phase")
COMPACT_MIXED_MODES = ("mixed", "phase", "closure", "closure-phase", "fold-phase", "write-phase", "pair-read-phase",
                       "pair-read", "admission-phase", "writeback-phase", "writeback-matched", *GROUP_MODES)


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


def sync_after(workload, step):
    return workload != "dirty-close" and (workload != "burst-sync" or (step + 1) % BURST_WRITES == 0)


def timed(target, clients, workload="sync", warm=WARM, before_timing=None, sizes=None, direct=False, fold_tails=False, target_beta=False):
    sizes = sizes if sizes is not None else (GRAIN,) * clients
    if workload == "burst-sync" and (warm % BURST_WRITES or STEPS % BURST_WRITES):
        raise ValueError("burst-sync requires full bursts in warmup and timing")
    first = []
    client_errors = []
    prepared = threading.Barrier(clients + 1, timeout=30)
    start = threading.Barrier(clients + 1, action=lambda: first.append(time.monotonic_ns()), timeout=120)

    def write_loop(index):
        size = sizes[index]
        path = target / FILES[1 if target_beta else index]
        keep_open = workload in ("sync", "burst-sync")
        flags = os.O_RDWR | (os.O_DIRECT if direct else 0)
        fd = os.open(path, flags) if keep_open else None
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
                            output = os.open(path, flags)
                        stage = "pwrite"
                        write_begin = time.monotonic_ns()
                        assert os.pwrite(output, buf, 0) == size
                        written = time.monotonic_ns()
                        stage = "fsync"
                        sync = sync_after(workload, step)
                        if sync:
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
                        rows.append((done - before, written - write_begin,
                                     synced - written if sync else None,
                                     None if keep_open else done - synced))
        finally:
            if keep_open:
                close_begin = time.monotonic_ns()
                os.close(fd)
        if workload == "burst-sync" or target_beta:
            done = time.monotonic_ns()
            rows[-1] = (*rows[-1][:3], done - close_begin)
        return rows, done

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
                p95_ms=metrics(columns[0]), pwrite_p95_ms=metrics(columns[1]),
                fsync_p95_ms=metrics([t for t in columns[2] if t is not None] or [0]),
                close_p95_ms=metrics([t for t in columns[3] if t is not None] or [0]), writes=clients * STEPS,
                fsyncs=sum(t is not None for t in columns[2]),
                **({"fold_p95_ms": metrics(columns[0][7::8]),
                    "delta_p95_ms": metrics([t for i, t in enumerate(columns[0]) if i % 8 != 7])}
                   if fold_tails else {})), (first[0], end)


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


def zfs_write_bytes(path):
    found = {}
    fields = {"direct_write_bytes", "arc_write_bytes"}
    for line in path.read_text().splitlines()[2:]:
        parts = line.split()
        if not parts or parts[0] not in fields:
            continue
        field = parts[0]
        if (len(parts) != 3 or parts[1] != "4" or not parts[2].isascii()
                or not parts[2].isdecimal() or field in found):
            raise ValueError(f"invalid OpenZFS {field} counter: {line}")
        found[field] = int(parts[2])
    if found.keys() != fields:
        raise ValueError(f"missing OpenZFS write byte counters in {path}")
    return found


def require_zfs_direct_bytes(before, after, expected):
    direct = after["direct_write_bytes"] - before["direct_write_bytes"]
    arc = after["arc_write_bytes"] - before["arc_write_bytes"]
    if direct != expected or arc < 0:
        raise ValueError(f"OpenZFS counted {direct} direct and {arc} ARC write bytes; expected {expected} direct bytes")
    return dict(zfs_direct_write_bytes=direct, zfs_arc_write_bytes=arc)


def check_headroom(amount):
    assert abs(amount - HEADROOM) <= HEADROOM_TOLERANCE, f"usable headroom {amount} exceeds tolerance"


def fill_zfs_headroom(name, pad, target=HEADROOM, limit=FILL_LIMIT):
    # Allocate real data, instead of using a quota to mimic the effect.
    # Hash the exact streamed bytes; verify the entire file after reimport.
    digest = hashlib.sha256()
    written = 0
    command("zpool", "sync", name)
    with pad.open("xb", buffering=0) as fill:
        for _ in range(8):
            available = zfs_use(name)["dataset_available"]
            if available <= target + HEADROOM_TOLERANCE:
                assert abs(available - target) <= HEADROOM_TOLERANCE, (available, target)
                break
            # Leave one grain above the target to absorb padding metadata.
            amount = (available - target - GRAIN) // GRAIN * GRAIN
            assert amount > 0 and written + amount <= limit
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


def compact_use(media, member, ids, grains, overwritten):
    values = command(media, "census", member, *ids, data=KEY).split()
    generation, capacity, live, free, retired, pinned, alpha, beta = map(int, values)
    if not (0 < generation and capacity == grains and live == 3 and min(free, retired, pinned) >= 0
            and free + live + retired == grains and pinned <= retired and pinned * GRAIN == overwritten
            and 0 < alpha <= generation and 0 < beta <= generation):
        raise ValueError(f"unexpected compact census: {values!r}")
    return dict(generation=generation, capacity_bytes=capacity * GRAIN, live_bytes=live * GRAIN,
                free_bytes=free * GRAIN, retired_bytes=retired * GRAIN, retained_retirement_bytes=pinned * GRAIN,
                effective_headroom=(free + retired - pinned) * GRAIN, inode_versions=[alpha, beta])


def compact_selector(member, generation, *, expected=None):
    first, second, witness = (pread(member, offset, FRAME) for offset in COPIES)
    if (len(first) != FRAME or first[:8] != b"TIDERNG1" or first != second
            or first != witness or word(first, 40) != generation):
        raise ValueError(f"compact selectors do not agree with census generation {generation}")
    if expected is not None and first != expected:
        raise ValueError("cold compact reopen changed the timed selector frame")
    return first


def compact_activity(before, after, clients, steps, grouped):
    old_alpha, old_beta = before["inode_versions"]
    alpha, beta = after["inode_versions"]
    versions = [alpha - old_alpha, beta - old_beta]
    if versions != ([steps] * clients + [0] * (len(FILES) - clients)):
        raise ValueError(f"each compact WRITE must advance its inode version once: {versions!r}")
    writes = clients * steps
    publications = after["generation"] - before["generation"]
    # No independent maintenance or epoch handoff runs inside this window.
    # Each adjacent generation selects one or two of the counted writes.
    pairs = writes - publications
    if not 0 <= pairs <= (steps if grouped and clients == 2 else 0):
        raise ValueError(f"unexpected compact publication count: {publications} for {writes} writes")
    return dict(publications=publications, grouped_pairs=pairs)


def compact_phases(path, window, compact, grains_per_write):
    rows = [r for r in struct.iter_unpack("=13Q", path.read_bytes())
            if window[0] <= r[1] and r[6] <= window[1]]
    assert len(rows) == STEPS, len(rows)
    assert all(r[10] == grains_per_write for r in rows)
    assert all(b[0] == a[0] + 1 and a[6] <= b[1] for a, b in zip(rows, rows[1:]))
    groups = {"all": rows}
    if compact:
        assert [r[8] for r in rows] == ([1] * 7 + [4]) * (STEPS // 8)
        groups.update(delta=[r for r in rows if r[8] == 1], fold=[r for r in rows if r[8] == 4])
    return {key: dict(count=len(group), pages_written=sum(r[8] for r in group),
                      pages_read_before_prepare=sum(r[7] for r in group),
                      pages_read_after_prepare=sum(r[9] for r in group),
                      bodies_verified=sum(r[10] for r in group),
                      publisher_p95_ms=metrics([r[6] - r[1] for r in group]),
                      barriers_median_ms=statistics.median(r[3] - r[2] + r[5] - r[4] for r in group) / 1e6)
            for key, group in groups.items()}




def ready_pairs(rows):
    # Count opportunities observed at the head's existing issue decision.
    # This is not a forecast of the schedule after changing publication.
    pairs = 0
    i = 0
    while i + 1 < len(rows):
        head, tail = rows[i:i + 2]
        if head[1] != tail[1] and tail[4] <= head[5]:
            pairs += 1
            i += 2
        else:
            i += 1
    return pairs

def mixed_compact_phases(publisher_path, owner_path, window, start_generation):
    owner_rows = [r for r in write_phases["OWNER"].iter_unpack(owner_path.read_bytes())
                  if window[0] <= r[3] and r[7] <= window[1]]
    pub_rows = [r for r in struct.iter_unpack("=13Q", publisher_path.read_bytes())
                if window[0] <= r[1] and r[6] <= window[1]]
    assert len(owner_rows) == len(pub_rows) == 2 * STEPS, (len(owner_rows), len(pub_rows))
    assert {ino: sum(row[1] == ino for row in owner_rows) for ino in (2, 3)} == {2: STEPS, 3: STEPS}
    groups = {name: [] for name in ("all", "alpha", "beta", "delta", "fold")}
    for i, (owner, pub) in enumerate(zip(owner_rows, pub_rows), 1):
        generation, ino, size, submit, ready, eligible, dispatch, collected = owner[:8]
        gen, begin, wb, we, nb, ne, end, prior, staged, pages, bodies, pread_ns, pwrite_ns = pub
        assert generation == gen == start_generation + i
        assert submit <= ready <= eligible <= dispatch <= begin <= wb <= we <= nb <= ne <= end <= collected
        fold = i % 8 == 0
        assert ino in (2, 3) and size == GRAIN * (2 if ino == 2 else 1)
        assert prior == 0 and staged == (4 if fold else 1) and bodies == size // GRAIN
        assert pages == (5 if fold else 5 + i % 8)
        stages = dict(submit_to_ready=ready-submit, ready_to_turn=eligible-ready,
                      build_and_dispatch=begin-eligible, stage_metadata=wb-begin,
                      witness=we-wb, verify_and_select=nb-we, normal=ne-nb,
                      converge_and_collect=collected-ne)
        # These are request intervals, not a division of host wall time.
        assert sum(stages.values()) == collected - submit
        stages.update(total=collected-submit, barriers=we-wb+ne-nb,
                      publisher=end-begin, publisher_dispatch=begin-dispatch,
                      collection=collected-end)
        for name in ("all", "alpha" if ino == 2 else "beta", "fold" if fold else "delta"):
            groups[name].append(stages)
    return {name: {stage: dict(median_ms=round(statistics.median(values) / 1e6, 5), p95_ms=metrics(values))
                   for stage, values in ((stage, [row[stage] for row in group]) for stage in group[0])}
            | {"count": len(group), "barrier_share": round(sum(row["barriers"] for row in group) /
                                                          sum(row["total"] for row in group), 5)}
            for name, group in groups.items()}, ready_pairs(owner_rows), owner_rows

def run_arm(root, binaries, stock, kind, clients, round_no, disk, trace=None, workload="sync", headroom=False, grains=GRANULES, capacity=False, publication=False, wide=False, mixed=False, compact_compare=False, group_direct=False, replace_compare=False):
    size = DATA + grains * GRAIN + 256 * 1024
    arena = kind in ("arena", "arena-live", "arena-wide", "arena-mixed", "arena-whole")
    compact = kind in ("compact", "compact-overlap", "compact-overlap-phase", "compact-replay-phase",
                       "compact-replay", "compact-fold-once-phase", "compact-fold-twice-phase", "compact-write-phase",
                       "compact-pair-phase", "compact-pair-read", "compact-admission-phase", "compact-writeback-phase",
                       "compact-writeback", "compact-group", "compact-replace")
    traced_overlap = compact and kind.endswith("-phase") and trace is not None
    tidefs = arena or compact
    grouped = kind == "compact-group"
    direct = group_direct or (compact_compare and tidefs and not replace_compare)
    media = binaries / "tidefs-compact-qa-media"
    live_grains = 3 if wide or compact_compare else 2
    write_size = (2 if wide else 1) * GRAIN
    sizes = (write_size, GRAIN)[:clients]
    target, member = root / "mount", root / "member"
    target.mkdir()
    suffix = secrets.token_hex(4)
    name = (f"arena-qa-{suffix}" if arena else f"compact-qa-{suffix}" if compact else f"tfovr{suffix}")
    ids = tuple(secrets.token_hex(16) for _ in range(3))
    zfs_ios = pathlib.Path("/proc/spl/kstat/zfs") / name / "iostats" if group_direct and kind == "zfs" else None
    locks, sockets = root / "locks", root / "sockets"
    for path in (locks, sockets):
        path.mkdir(mode=0o700)
    env = {k: v for k, v in os.environ.items() if not k.startswith("TIDEFS_") and k != "LD_PRELOAD"}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="42" * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(GRAIN))
    workers = []
    owner = None
    zfs_created = False
    log = (root / "owner.log").open("w+b")

    barrier_log = root / "barriers.bin" if not publication else pathlib.Path("/run") / f"arena-phases-{suffix}.bin"

    owner_trace = barrier_log.with_suffix(".owner")
    broker_trace = barrier_log.with_suffix(".write")
    trace_broker = kind in ("compact-write-phase", "compact-pair-phase", "compact-admission-phase", "compact-writeback-phase")
    pair_read = kind in ("compact-pair-read", "compact-pair-phase")

    def launch(*args, data=None, proc_env=None, title=None):
        executable = args[0] if title else None
        if title:
            args = (title, *args[1:])
        p = sp.Popen(args, executable=executable, env=proc_env if proc_env is not None else env, stdin=sp.PIPE if data is not None else sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        if data is not None:
            with p.stdin:
                p.stdin.write(data)
        return p

    def attach(trace_owner=False, cold=False):
        nonlocal owner
        if tidefs:
            options = dict(env)
            if kind == "arena-live":
                options["TIDEFS_ARENA_QA_LIVE_WRITE"] = "1"
            if kind in ("arena-wide", "arena-mixed", "arena-whole"):
                options["TIDEFS_ARENA_QA_COMMIT_WIDE_WRITE"] = "1"
            if kind in ("arena-mixed", "arena-whole"):
                options["TIDEFS_ARENA_QA_MIXED_ADMISSION"] = "1"
            if kind == "arena-whole":
                options["TIDEFS_ARENA_QA_WHOLE_HOST_POST"] = "1"
            if kind in ("compact-replay", "compact-replay-phase"):
                options["TIDEFS_COMPACT_QA_REPLAY_PUBLICATION"] = "1"
            if kind == "compact-replace" and not cold:
                options["TIDEFS_COMPACT_QA_REPLACE"] = "1"
            if grouped and not cold:
                options["TIDEFS_COMPACT_QA_CHECKPOINT_GROUP"] = "1"
            if kind == "compact-fold-twice-phase":
                options["TIDEFS_COMPACT_QA_REVALIDATE_FOLD"] = "1"
            if trace_owner:
                options.update(LD_PRELOAD=str(trace), TIDEFS_ARENA_BARRIER_LOG=str(barrier_log))
                if traced_overlap:
                    options["TIDEFS_COMPACT_OWNER_TRACE"] = str(owner_trace)
            executable = binaries / ("tidefs-compact-qa-mount" if compact else "tidefs-arena-mount")
            owner = launch(executable, member, target, locks, sockets, name, *ids,
                           *(["--write-overlap" if kind not in ("compact", "compact-replace") else "--write"] if compact and not cold else []),
                           data=KEY, proc_env=options, title=f"tidefsd {name}")
        else:
            owner = launch(stock, "pool", "import", name, "--foreground", "--mountpoint", target,
                           "-o", "noatime", "--devices", member)
        until(lambda: mounted(target) or owner.poll() is not None, f"{kind} mount")
        assert owner.poll() is None

    def detach():
        nonlocal owner
        if tidefs:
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
            command(binaries / "tidefs-arena-seed", member, name, *ids, str(grains), *(["--wide-alpha"] if live_grains == 3 else []), data=KEY)
        if compact:
            command(media, "seed", member, *ids, "compare", str(grains), data=KEY)
        with member.open("r+b" if tidefs else "x+b") as f:
            os.posix_fallocate(f.fileno(), 0, size)
            os.fsync(f.fileno())
        stat = member.stat()
        assert stat.st_size == size and stat.st_blocks * 512 >= size
        if tidefs:
            for lane in ("read", "write"):
                service = (binaries / "tidefs-compact-qa-media", lane, sockets, locks, "2") if compact else (
                    binaries / "tidefs-arena-host", lane, sockets, locks, "3", "2")
                service_env = env.copy()
                if lane == "write" and trace_broker:
                    service_env["TIDEFS_COMPACT_QA_WRITE_TRACE"] = str(broker_trace)
                    if kind == "compact-admission-phase":
                        service_env["TIDEFS_COMPACT_QA_ADMISSION_TRACE"] = "1"
                if lane == "write" and pair_read:
                    service_env["TIDEFS_COMPACT_QA_PAIR_READ"] = "1"
                if lane == "write" and kind in ("compact-writeback-phase", "compact-writeback"):
                    service_env["TIDEFS_COMPACT_QA_WRITEBACK"] = "1"
                workers.append(launch(*service, proc_env=service_env))
                until((sockets / f"arena-{lane}.sock").is_socket, f"{lane} socket")
            attach(trace_owner=trace is not None and (traced_overlap or clients != 2 or not compact_compare))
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
        if live_grains == 3:
            expected[0] += b"C" * GRAIN
        if not tidefs:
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

        initial_use = (compact_use(media, member, ids, grains, 0) if compact else arena_use(member, grains, live_grains=live_grains)
                       if arena else zfs_use(name) if zfs_created else None)
        before = disk_stat()
        warm = HEADROOM_WARM if headroom or capacity else WARM
        timing_use, pad, pad_size, pad_digest = None, target / "headroom-pad", 0, None
        initial_births = {}
        zfs_before = None

        def start_headroom_measurement():
            nonlocal before, timing_use, pad_size, pad_digest, zfs_before
            if compact:
                timing_use = compact_use(media, member, ids, grains, sum(sizes))
                if not replace_compare:
                    compact_activity(initial_use, timing_use, clients, warm, grouped)
            elif arena:
                timing_use = arena_use(member, grains, births=initial_births, live_grains=live_grains)
                if headroom:
                    check_headroom(timing_use["effective_headroom"])
                    assert timing_use["free_bytes"] == 2 * GRAIN
                assert timing_use["retained_retirement_bytes"] == sum(sizes)
            else:
                if kind == "zfs-compact-filled":
                    target_headroom = (grains - live_grains) * GRAIN - sum(sizes)
                    pad_size, pad_digest = fill_zfs_headroom(name, pad, target_headroom, 64 << 20)
                elif capacity or kind == "zfs-roomy":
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
            if zfs_ios is not None:
                zfs_before = zfs_write_bytes(zfs_ios)
            before = disk_stat()

        row, window = timed(target, clients, workload, warm=warm,
                            before_timing=start_headroom_measurement if headroom or capacity else None,
                            sizes=sizes, direct=direct, fold_tails=compact and clients == 1 and not replace_compare,
                            target_beta=replace_compare)
        after = disk_stat()
        if zfs_ios is not None:
            row.update(require_zfs_direct_bytes(zfs_before, zfs_write_bytes(zfs_ios), STEPS * sum(sizes)))
        timed_selector = None
        if compact:
            final_use = compact_use(media, member, ids, grains, sum(sizes))
            timed_selector = compact_selector(member, final_use["generation"])
            if replace_compare:
                expected_turns = row["fsyncs"] if kind == "compact-replace" else row["writes"]
                publications = final_use["generation"] - timing_use["generation"]
                before_alpha, before_beta = timing_use["inode_versions"]
                after_alpha, after_beta = final_use["inode_versions"]
                if (publications, after_alpha - before_alpha, after_beta - before_beta) != (expected_turns, 0, expected_turns):
                    raise ValueError(f"incorrect durable turns: {publications} for {expected_turns} expected")
                row["publications"] = publications
            else:
                row.update(compact_activity(timing_use, final_use, clients, STEPS, grouped))
            assert final_use["effective_headroom"] == timing_use["effective_headroom"]
        elif arena:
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
                    words = clients if kind in ("arena-wide", "arena-mixed", "arena-whole") else clients + 1
                    assert row["publications"] == STEPS * words
            assert initial_use["retired_bytes"] == 0
            assert initial_use["free_bytes"] == (grains - live_grains) * GRAIN
            row["publications_with_warmup"] = final_use["generation"] - initial_use["generation"]
            assert row["publications_with_warmup"] >= clients * (warm + STEPS)
        elif zfs_created:
            # Dirty close uses sync=always. Force normal TXG drain for the
            # usage census outside the timing and device-counter windows.
            command("zpool", "sync", name)
            final_use = zfs_use(name)
            if kind == "zfs-compact-filled":
                row["pad_bytes"] = pad_size
            if headroom:
                if kind == "zfs-roomy":
                    assert final_use["dataset_available"] >= 8 * HEADROOM
                else:
                    check_headroom(final_use["dataset_available"])
                row["pad_bytes"] = pad_size
        else:
            final_use = None
        row.update(occupancy_start=timing_use if headroom or capacity else initial_use, occupancy_end=final_use)
        if trace is not None and (clients != 2 or not compact_compare):
            if compact_compare:
                row["publisher_phases"] = compact_phases(barrier_log, window, compact, write_size // GRAIN)
            elif publication:
                row["publisher_phases"] = publication_phases(barrier_log, window, clients * STEPS)
            else:
                row["barriers"] = split_barriers(barrier_log, window)
                assert row["barriers"]["overwrite"]["count"] == clients * STEPS
        assert member.stat().st_size == size
        detach()
        if traced_overlap:
            row["mixed_phases"], row["ready_pairs"], owner_rows = mixed_compact_phases(
                barrier_log, owner_trace, window, timing_use["generation"])
            if trace_broker:
                observed = write_phases["broker_rows"](broker_trace)
                assert len(observed) == 2 * (warm + STEPS) and all(r[13] == 1 for r in observed)
                assert all(any(r[14:]) == (kind == "compact-admission-phase") for r in observed)
                row["write_phases"] = write_phases["summarize"](owner_rows, observed, ids, metrics)
        begin = time.monotonic_ns()
        if zfs_created:
            command("zpool", "import", "-d", member, "-o", "cachefile=none", name)
        else:
            attach(cold=compact)
        if replace_compare:
            verify(target / "alpha", expected[0])
            verify(target / "beta", body(0, STEPS - 1))
        else:
            verify(target / "alpha", body(0, STEPS - 1, write_size) + expected[0][write_size:])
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
            if tidefs:
                assert pread(member, DATA + index * GRAIN, GRAIN) == expected[index][:GRAIN]
                if live_grains == 3 and index == 0:
                    assert pread(member, DATA + 2 * GRAIN, GRAIN) == expected[index][GRAIN:]
            elif kind == "stock":
                assert command(stock, "snapshot", "extract", f"{name}@retained", file, env=env) == expected[index]
            else:
                verify(retained / file, expected[index])
        if zfs_created:
            command("zfs", "destroy", f"{name}/verify")
            assert not mounted(retained)
        if compact:
            compact_selector(member, final_use["generation"], expected=timed_selector)
            row["selected_generation"] = final_use["generation"]
        elif tidefs:
            copies = [pread(member, offset, FRAME) for offset in COPIES]
            assert copies[0] == copies[1] == copies[2]
            row["selected_generation"] = word(copies[0], 40)
        elif zfs_created:
            row["zfs_alloc"] = int(command("zpool", "list", "-Hp", "-o", "alloc", name))
        detach()
        row.update(sectors=after[6] - before[6], write_ios=after[4] - before[4], flushes=after[15] - before[15])
        event(arm=kind, grid=grains, write_size=write_size, member_bytes=size, workload=workload,
              clients=clients, round=round_no, direct_requested=direct, result="ok", **row)
        return row
    except Exception as error:
        log.seek(0, 2)
        log.seek(max(0, log.tell() - 1500))
        event(arm=kind, grid=grains, write_size=write_size, member_bytes=size, workload=workload, clients=clients, round=round_no, direct_requested=direct, result="failed", error=str(error),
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
        if publication or compact_compare:
            barrier_log.unlink(missing_ok=True)
            owner_trace.unlink(missing_ok=True)
            broker_trace.unlink(missing_ok=True)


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
    modes.add_argument("--compare-compact", choices=("clean", "trace", "mixed", "idle", "phase", "closure", "closure-phase", "fold-phase", "write-phase", "pair-read-phase", "pair-read", "admission-phase", "writeback-phase", "writeback-matched", REPLACE_MODE, *GROUP_MODES))
    parser.add_argument("--compact-width", type=int, choices=(1, 2), default=1)
    parser.add_argument("--compact-grid", type=int, choices=(64, 256))
    parser.add_argument("--compact-trace", type=pathlib.Path)
    parser.add_argument("--compact-scratch", type=pathlib.Path)
    args = parser.parse_args()
    compact_compare = args.compare_compact is not None
    group_matched = args.compare_compact in GROUP_MODES
    replace_compare = args.compare_compact == REPLACE_MODE
    complete_batch = group_matched or replace_compare
    group_direct = args.compare_compact == "group-direct"
    if (args.compare_compact in COMPACT_TRACE_MODES) != (args.compact_trace is not None):
        parser.error("compact trace mode requires --compact-trace")
    if complete_batch and args.compact_scratch is None:
        parser.error(f"{args.compare_compact} requires a fresh --compact-scratch directory")
    if replace_compare and (args.compact_width != 1 or args.compare_wide):
        parser.error("compact replacement requires one whole grain on beta")
    if compact_compare and (args.compact_width == 2 or args.compare_compact in COMPACT_MIXED_MODES):
        args.compare_wide = True
    wide = args.compare_wide or args.compare_mixed or args.compare_whole
    grids = (64, 256) if wide else CAPACITY_GRIDS
    if compact_compare:
        grids = (args.compact_grid,) if args.compact_grid else (64, 256)
    capacity = compact_compare or wide or args.compare_capacity or args.trace_publication is not None
    headroom = args.compare_headroom or args.compare_zfs_fill
    scratch = args.scratch.resolve(strict=True)
    if (os.geteuid() != 0 or os.uname().nodename != args.disposable_host or not mounted(scratch)
            or os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt")):
        parser.error("requires the named disposable host, a private mount namespace, and its scratch mount")
    if (args.trace_publication or args.compact_trace) and (command("stat", "-f", "-c", "%T", "/run").strip() != b"tmpfs"
                                   or os.stat("/run").st_dev == os.stat("/proc/1/root/run").st_dev):
        parser.error("publication trace requires private tmpfs at /run")
    disk_id = command("findmnt", "-rn", "-M", scratch, "-o", "MAJ:MIN").decode().strip()
    disk = pathlib.Path("/sys/dev/block") / disk_id / "stat"
    if not disk.exists() or command("findmnt", "-rn", "-M", scratch, "-o", "FSTYPE").strip() != b"ext4":
        parser.error("requires the dedicated ext4 scratch device")
    if args.compact_scratch:
        workdir = args.compact_scratch.resolve(strict=True)
        if (not compact_compare or workdir.parent != scratch or workdir.is_symlink()
                or not workdir.is_dir() or any(workdir.iterdir())):
            parser.error("compact scratch must be a fresh child of the dedicated mount")
    else:
        workdir = scratch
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
    if compact_compare:
        arms = {
            "clean": ("arena-whole", "compact", "zfs", "zfs-compact-filled"),
            "trace": ("arena-whole", "compact"),
            "mixed": ("arena-whole", "compact-overlap", "zfs", "zfs-compact-filled"),
            "idle": ("compact", "compact-overlap"),
            "phase": ("compact-overlap", "compact-overlap-phase"),
            "closure": ("compact-replay", "compact-overlap"),
            "closure-phase": ("compact-replay-phase", "compact-overlap-phase"),
            "fold-phase": ("compact-fold-twice-phase", "compact-fold-once-phase"),
            "write-phase": ("compact-overlap", "compact-overlap-phase", "compact-write-phase"),
            "pair-read-phase": ("compact-write-phase", "compact-pair-phase"),
            "pair-read": ("compact-overlap", "compact-pair-read"),
            "admission-phase": ("compact-write-phase", "compact-admission-phase"),
            "writeback-phase": ("compact-write-phase", "compact-writeback-phase"),
            "writeback-matched": ("compact-overlap", "compact-writeback", "zfs"),
            REPLACE_MODE: ("compact", "compact-replace", "zfs"),
            **dict.fromkeys(GROUP_MODES, ("compact-overlap", "compact-group", "zfs")),
        }
        workloads = {"sync": arms[args.compare_compact]}
        if complete_batch:
            workloads["burst-sync"] = workloads["sync"]
    kinds = {kind for arms in workloads.values() for kind in arms}
    bins = [args.stock] if "stock" in kinds else []
    if any(kind.startswith("arena") for kind in kinds):
        bins.extend(args.bin_dir / f"tidefs-arena-{name}" for name in ("host", "mount", "seed"))
    if compact_compare:
        bins.extend(args.bin_dir / f"tidefs-compact-qa-{name}" for name in ("mount", "media"))
    event(member_bytes=SIZE if not capacity else None, compact_mode=args.compare_compact, warmups=HEADROOM_WARM if headroom or capacity else WARM, steps=STEPS,
          grids=grids if capacity else (GRANULES,),
          burst_writes=BURST_WRITES if "burst-sync" in workloads else None,
          headroom_target=HEADROOM if headroom else None, zfs=command("zfs", "version").decode().splitlines(),
          kernel=os.uname().release, cpus=len(os.sched_getaffinity(0)),
          binaries={p.name: command("sha256sum", p).decode().split()[0] for p in bins})
    complete = True
    rounds = range(1, 4)
    for grains in grids if capacity else (GRANULES,):
        for workload, arms in workloads.items():
            for clients in (2,) if args.compare_compact in COMPACT_MIXED_MODES else (1,) if args.compare_wide or compact_compare else (2,) if args.compare_mixed else (1, 2):
                rows = {kind: {} for kind in arms}
                for round_no in rounds:
                    order = (round_no - 1) % len(arms)
                    for kind in arms[order:] + arms[:order]:
                        with tempfile.TemporaryDirectory(prefix="overwrite-", dir=workdir) as root:
                            result = run_arm(pathlib.Path(root), args.bin_dir, args.stock, kind, clients, round_no, disk,
                                             trace=args.trace_barriers or args.trace_publication or args.compact_trace,
                                             workload=workload, headroom=headroom, grains=grains,
                                             capacity=capacity, publication=args.trace_publication is not None or args.compact_trace is not None,
                                             wide=wide, mixed=args.compare_mixed, compact_compare=compact_compare,
                                             group_direct=group_direct, replace_compare=replace_compare)
                            if result is not None:
                                rows[kind][round_no] = result
                if complete_batch:
                    missing = {kind: sorted(set(rounds).difference(samples))
                               for kind, samples in rows.items() if len(samples) != len(rounds)}
                    if missing:
                        complete = False
                        event(grid=grains, workload=workload, clients=clients,
                              result="incomplete", missing_rounds=missing)
                        continue
                for kind, by_round in rows.items():
                    samples = by_round.values()
                    if len(samples) == len(rounds):
                        client_p95 = [statistics.median(values) for values in zip(*(row["client_p95_ms"] for row in samples))]
                        fields = ("mib_s", "p95_ms", "pwrite_p95_ms", "fsync_p95_ms", "close_p95_ms",
                                  "reopen_read_ms", "sectors", "write_ios", "flushes")
                        if group_matched and kind != "zfs":
                            fields += ("publications", "grouped_pairs")
                        if replace_compare and kind != "zfs":
                            fields += ("publications",)
                        if group_direct and kind == "zfs":
                            fields += ("zfs_direct_write_bytes", "zfs_arc_write_bytes")
                        event(arm=kind, grid=grains, workload=workload, clients=clients, result="median", client_p95_ms=client_p95,
                              **{field: statistics.median(row[field] for row in samples) for field in fields})
                    else:
                        if not (args.compare_mixed and kind == "arena-wide"):
                            complete = False
                        event(arm=kind, grid=grains, workload=workload, clients=clients,
                              result="incomplete", successful=len(samples))
    if (args.compare_live_write or headroom or capacity) and not complete:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
