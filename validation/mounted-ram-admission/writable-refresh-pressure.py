#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check pressure on refreshed windows and isolation between writable Pools."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import subprocess as sp
import tempfile

from run import PAYLOAD_LIMIT, ROOT, Pool, assert_locked, configure, require_private_runtime

spec = importlib.util.spec_from_file_location('demand', Path(__file__).with_name('writable-overlap-demand.py'))
demand = importlib.util.module_from_spec(spec)
spec.loader.exec_module(demand)
PAGE, OFFSETS = demand.PAGE, demand.OFFSETS
FILE_BYTES = 96 << 10
FILES = 192
PATCH_PAGE = OFFSETS[7]


def bulk_bytes(i):
    return bytes([i + 1]) * FILE_BYTES


def seed(pool, byte, pressured):
    pool.seed()
    pool.mount('seed-pressure-files', '--options', 'noatime')
    body = random.Random(byte).randbytes(1 << 20)
    assert (pool.mnt / 'hot').write_bytes(body) == len(body)
    if pressured:
        for i in range(FILES):
            assert (pool.mnt / f'bulk-{i:03d}').write_bytes(bulk_bytes(i)) == FILE_BYTES
    sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
    pool.export()
    return body


def sample(pool):
    status = pool.status()
    assert status['mounted_cache_host_admission'] == 'reserved', status
    cache = status['mounted_read_cache']
    assert cache['limit_bytes'] == PAYLOAD_LIMIT and cache['dataset_limit_bytes'] == PAYLOAD_LIMIT // 2, cache
    assert cache['sampling']['unavailable_mounts'] == 0 and cache['sampling']['sampled_mounts'] == 1, cache
    now = cache['residency']
    assert now['table_bytes'] + now['whole_file_bytes'] + now['window_bytes'] == cache['retained_bytes'], cache
    assert cache['retained_bytes'] <= cache['dataset_limit_bytes'], cache
    if cache['retained_bytes']:
        [root] = cache['datasets']
        assert root['dataset_id'] == ROOT and root['retained_bytes'] == cache['retained_bytes'], cache
        assert root['mount_residency'] == now and root['mount_activity'] == cache['activity'], cache
    text = pool.status(text=True)
    fields = text.split('payload now: ', 1)[1].splitlines()[0].split()
    assert all(f'{key}={value}' in fields for key, value in now.items()), (text, now)
    return {key: cache[key] for key in ('retained_bytes', 'residency', 'activity')}


def refresh(pool, stack, body, marker):
    path = pool.mnt / 'hot'
    writer = stack.enter_context(path.open('r+b', buffering=0))
    prime = [demand.reopen_pass(pool, path, body, [])['untouched'] for _ in range(3)]
    assert [p['window_hits'] for p in prime] == [0, 0, len(OFFSETS)], prime
    before = sample(pool)
    assert before['residency']['windows'] == len(OFFSETS) and before['retained_bytes'] == 131268, before
    start = PATCH_PAGE + 29
    data = bytes([marker]) * 8
    assert body[start:start + len(data)] != data
    assert os.pwrite(writer.fileno(), data, start) == len(data)
    os.fsync(writer.fileno())
    body = body[:start] + data + body[start + len(data):]
    after = sample(pool)
    # The original measured carrier predates these two counters. On a
    # carrier that reports them, the write must count exactly eight bytes.
    delta = {key: after['activity'][key] - value for key, value in before['activity'].items()
             if after['activity'][key] != value}
    expected = dict(window_refreshes=1, window_refresh_bytes=len(data)) if 'window_refreshes' in before['activity'] else {}
    assert delta == expected, (after, before)
    assert after['retained_bytes'] == before['retained_bytes'] and after['residency'] == before['residency'], (after, before)
    reader = stack.enter_context(path.open('rb', buffering=0))
    os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
    # Make the changed page one of the preferred trim survivors.
    order = [off for off in OFFSETS if off != PATCH_PAGE] + [PATCH_PAGE]
    read = demand.read_group(pool, reader.fileno(), body, order, advised=False)
    assert read['window_hits'] == len(OFFSETS) and read['misses'] == 0, read
    return body, reader


def observe(a, b, bodies, readers, peer_readers):
    hot, held = refresh(a, readers, bodies[0], 0x7f)
    peer, _ = refresh(b, peer_readers, bodies[1], 0xc3)
    before_a, before_b = sample(a), sample(b)
    trimmed_after = None
    for i in range(FILES):
        # Hold the new descriptors open, so RELEASE cannot free a copy.
        fd = readers.enter_context((a.mnt / f'bulk-{i:03d}').open('rb', buffering=0))
        assert fd.read(FILE_BYTES) == bulk_bytes(i), i
        # First possible dataset byte limit, even with no table charge.
        if (i + 1) * FILE_BYTES + before_a['retained_bytes'] < (PAYLOAD_LIMIT // 2) - FILE_BYTES:
            continue
        now = sample(a)
        if now['activity']['window_trims'] > before_a['activity']['window_trims']:
            trimmed_after = i + 1
            break
    assert trimmed_after is not None, now
    assert now['residency']['whole_files'] > 0 and now['residency']['cluster_entries'] == 0, now
    assert now['residency']['windows'] == 2 and now['residency']['window_bytes'] == 2 * PAGE, now
    assert now['activity']['window_trims'] - before_a['activity']['window_trims'] == 1, now
    # The trim releases the old 64-bit bitmap as well as payload pages.
    assert now['activity']['window_trim_bytes'] - before_a['activity']['window_trim_bytes'] == (
        (len(OFFSETS) - 2) * PAGE + 8), now
    assert now['activity']['sibling_evictions'] == before_a['activity']['sibling_evictions'] == 0
    assert now['activity']['invalidations'] == before_a['activity']['invalidations']
    assert sample(b) == before_b

    # The original read descriptor is still open. Check unchanged kernel
    # contents first, then use an ordinary reopen to check the retained pair.
    buffered = demand.read_group(a, held.fileno(), hot, OFFSETS, advised=False)
    assert buffered['hits'] == buffered['misses'] == 0, buffered
    cold = demand.reopen_pass(a, a.mnt / 'hot', hot, [PATCH_PAGE])
    assert cold['untouched']['misses'] == len(OFFSETS) - 2, cold
    assert cold['untouched']['window_hits'] == cold['changed']['window_hits'] == 1, cold
    peer_reads = demand.reopen_pass(b, b.mnt / 'hot', peer, [])['untouched']
    assert peer_reads['window_hits'] == len(OFFSETS) and peer_reads['misses'] == 0, peer_reads
    after_b = sample(b)
    assert after_b['residency'] == before_b['residency'] and after_b['retained_bytes'] == before_b['retained_bytes']
    assert after_b['activity']['evictions'] == before_b['activity']['evictions'] == 0
    return (hot, peer), dict(files_read=trimmed_after, a_before=before_a, a_pressure=now,
                             b_before=before_b, b_after=after_b,
                             held=buffered, reopened=cold, peer_reopened=peer_reads)


def main(cli, scratch, rounds):
    require_private_runtime()
    for i in range(rounds):
        with tempfile.TemporaryDirectory(prefix='writable-refresh-pressure-', dir=scratch) as root, ExitStack() as cleanup:
            # Keep two reserved slots in one private runtime. Rotate which
            # Pool claims the first slot without changing the pressure target.
            policy = Path('/run/tidefs/cache-ram')
            if i == 0:
                configure('two')
            a = Pool(cli, Path(root) / 'pressure', b'a')
            b = Pool(cli, Path(root) / 'peer', b'b')
            for pool in (a, b):
                cleanup.callback(pool.close)
            bodies = (seed(a, 420, True), seed(b, 421, False))
            order = (a, b) if i % 2 == 0 else (b, a)
            for pool in order:
                pool.mount('writable', '--options', 'noatime')
                assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
            for slot in (policy / 'slot-0', policy / 'slot-1'):
                assert_locked(slot, True)
            with ExitStack() as peer_readers:
                with ExitStack() as readers:
                    bodies, evidence = observe(a, b, bodies, readers, peer_readers)
                a.export()
                assert_locked(policy / f'slot-{i % 2}', False)
                assert_locked(policy / f'slot-{1 - i % 2}', True)
                after = sample(b)
                assert after == evidence['b_after'], (after, evidence['b_after'])
            b.export()
            for pool, body in zip((a, b), bodies):
                pool.mount('verify', '--read-only')
                assert (pool.mnt / 'hot').read_bytes() == body
                pool.export()
            print(json.dumps(dict(round=i, **evidence)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 7), default=2)
    args = parser.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
