#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare synced overwrites and subsequent buffered reads on four mounted carriers."""

import argparse
from contextlib import ExitStack, contextmanager, nullcontext
import importlib.util
import json
import os
from pathlib import Path
import random
import secrets
import shutil
import subprocess as sp
import tempfile
from time import monotonic_ns, sleep

spec = importlib.util.spec_from_file_location('ceph_reference', Path(__file__).with_name('fixed-ceph-reference.py'))
ceph = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ceph)
ceph_mount, workload = ceph.ceph_mount, ceph.workload
from run import mounted


PAGE = 4096
OFFSETS = tuple((64 + (23 * i) % 32) * PAGE for i in range(32))
CARRIERS = ('tidefs', 'zfs', 'ceph-fuse', 'ceph-kernel')
WORKLOADS = ('reopen', 'held')
READ_SHAPES = ('page-reopen', 'range-reopen')
STATS = ('hits', 'misses', 'window_hits', 'window_refreshes', 'window_refresh_bytes')
EPOCHS = 8


def command(*args):
    return sp.check_output(args, text=True, timeout=60).strip()


def export_zfs(pool, point):
    # Drop this test mount explicitly before exporting the guest-visible
    # pool. The kernel can finish retiring the just-closed vnodes later.
    if mounted(point):
        command('umount', '--no-canonicalize', point)
    for _ in range(50):
        reply = sp.run(['zpool', 'export', pool], capture_output=True, text=True, timeout=60)
        if reply.returncode == 0:
            return
        if f"cannot export '{pool}': pool is busy" not in reply.stderr:
            break
        sleep(.1)
    raise AssertionError((pool, reply.stdout, reply.stderr))


@contextmanager
def reference(work):
    # The disposable guest must have no other imported ZFS pools. Create
    # and import only the member we create here, never a scanned device.
    pool = 'wref' + secrets.token_hex(4)
    member = work / 'member'
    point = work / 'mount'
    point.mkdir()
    with member.open('xb') as f:
        f.truncate(256 << 20)
    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
            '-O', 'atime=off', '-O', 'compression=off', '-O', 'checksum=blake3',
            '-O', 'recordsize=128K', '-O', 'sync=standard', pool, member)
    try:
        yield pool, member, point
    finally:
        export_zfs(pool, point)


def open_reader(path):
    f = path.open('rb', buffering=0)
    try:
        os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
    except BaseException:
        f.close()
        raise
    return f


def read_pass(reader, expected):
    for offset in OFFSETS:
        assert os.pread(reader.fileno(), PAGE, offset) == expected[offset:offset + PAGE], offset


def read_contiguous(reader, expected):
    start = min(OFFSETS)
    width = len(OFFSETS) * PAGE
    assert os.pread(reader.fileno(), width, start) == expected[start:start + width], start


def read_stats(pool):
    if pool is None:
        return None
    status = pool.status()
    report = status['mounted_read_cache']
    assert status['mounted_cache_host_admission'] == 'reserved', status
    assert report['sampling']['sampled_mounts'] == 1 and report['sampling']['unavailable_mounts'] == 0, report
    return {key: report['activity'][key] for key in STATS}


def measure(path, mode, seed, pool):
    assert mode in WORKLOADS + READ_SHAPES, mode
    held = mode == 'held'
    contiguous = mode == 'range-reopen'
    read = read_contiguous if contiguous else read_pass
    body = random.Random(420).randbytes(1 << 20)
    rng = random.Random(seed)
    with path.open('xb', buffering=0) as writer:
        assert writer.write(body) == len(body)
        os.fsync(writer.fileno())
    for _ in range(3):
        with open_reader(path) as reader:
            read_pass(reader, body)
    with path.open('r+b', buffering=0) as writer, (open_reader(path) if held else nullcontext()) as reader:
        if held:
            read_pass(reader, body)
        before = read_stats(pool)
        rows = []
        for epoch in range(EPOCHS):
            offset = OFFSETS[(epoch * 7) % len(OFFSETS)] + 29
            data = rng.randbytes(8)
            end = offset + len(data)
            assert body[offset:end] != data
            body = body[:offset] + data + body[end:]
            start = monotonic_ns()
            count = os.pwrite(writer.fileno(), data, offset)
            wrote = monotonic_ns()
            assert count == len(data)
            os.fsync(writer.fileno())
            synced = monotonic_ns()
            for _ in range(2):
                with (nullcontext(reader) if held else open_reader(path)) as current:
                    read(current, body)
            done = monotonic_ns()
            rows.append(dict(write_ns=wrote - start, sync_ns=synced - wrote,
                             reads_ns=done - synced, total_ns=done - start))
        after = read_stats(pool)
        delta = {key: after[key] - before[key] for key in STATS} if before is not None else None
        if delta is not None:
            reads = 0 if held else EPOCHS * (1 if contiguous else len(OFFSETS)) * 2
            assert delta == dict(hits=reads, misses=0, window_hits=reads,
                                 window_refreshes=EPOCHS, window_refresh_bytes=8 * EPOCHS), delta
        return body, rows, delta


def verify(mountpoint, entries):
    for name, body in entries:
        assert (mountpoint / name).read_bytes() == body, (mountpoint, name)


def main(cli, runtime, rounds, compare_shapes):
    modes = READ_SHAPES if compare_shapes else WORKLOADS
    workload.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    assert not command('zpool', 'list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    workload.configure('one')
    # Keep the owned member and logs if cleanup or verification fails.
    work = Path(tempfile.mkdtemp(prefix='writable-reference-', dir=runtime))
    with ExitStack() as stack:
        pool = workload.Pool(cli, work / 'tidefs', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('writable-reference', '--options', 'noatime')
        zfs_dir = work / 'zfs'
        zfs_dir.mkdir()
        fuse_point, kernel_point = work / 'ceph-fuse', work / 'ceph-kernel'
        fuse_point.mkdir()
        kernel_point.mkdir()
        expected = {carrier: [] for carrier in CARRIERS}
        with ExitStack() as mounted:
            zfs, member, zfs_point = mounted.enter_context(reference(zfs_dir))
            fus = mounted.enter_context(ceph_mount(runtime, fuse_point, kernel=False, writable=True))
            kernel = mounted.enter_context(ceph_mount(runtime, kernel_point, kernel=True, writable=True))
            points = dict(zip(CARRIERS, (pool.mnt, zfs_point, fus, kernel)))
            for i in range(rounds):
                for j, mode in enumerate(modes if i % 2 == 0 else modes[::-1]):
                    shift = (i + 2 * j) % len(CARRIERS)
                    for carrier in CARRIERS[shift:] + CARRIERS[:shift]:
                        name = f'{carrier}-{mode}-{i}'
                        body, phases, stats = measure(points[carrier] / name, mode,
                                                      421 + i, pool if carrier == 'tidefs' else None)
                        expected[carrier].append((name, body))
                        print(json.dumps(dict(round=i, mode=mode, carrier=carrier, phases=phases,
                                              owner_activity=stats)), flush=True)
        pool.export()
        pool.mount('verify-reference', '--read-only')
        verify(pool.mnt, expected['tidefs'])
        pool.export()
        command('zpool', 'import', '-d', member, '-o', 'cachefile=none', '-o', 'readonly=on', zfs)
        try:
            verify(zfs_point, expected['zfs'])
        finally:
            export_zfs(zfs, zfs_point)
        with ceph_mount(runtime, fuse_point, kernel=False) as fuse:
            verify(fuse, expected['ceph-fuse'])
        with ceph_mount(runtime, kernel_point, kernel=True) as kernel:
            verify(kernel, expected['ceph-kernel'])
    assert not command('zpool', 'list', '-H', '-o', 'name')
    shutil.rmtree(work)
    print(json.dumps(dict(verified_files=8 * rounds)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('ceph_runtime', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    parser.add_argument('--compare-read-shapes', action='store_true',
                        help='compare 4 KiB and 128 KiB reads with a reader reopen for each pass')
    args = parser.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.ceph_runtime.resolve(strict=True),
         args.rounds, args.compare_read_shapes)
