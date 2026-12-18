#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare forward-fill policies on mounted buffered reads."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import random
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, ROOT, configure, require_private_runtime

PAGE, FRAME = 4096, 128 << 10
START = FRAME + PAGE
NEAR = tuple(START + PAGE * n for n in range(1, 8))
FAR = (11 * PAGE, 18 * PAGE, FRAME + 14 * PAGE, 2 * FRAME + 9 * PAGE,
       2 * FRAME + 18 * PAGE, 3 * FRAME + 7 * PAGE, 3 * FRAME + 12 * PAGE)
FILLER_BYTES = 96 << 10
ACTIVITY = ('hits', 'misses', 'window_hits', 'window_fills', 'window_fill_bytes', 'refused_fills',
            'evictions', 'evicted_bytes', 'sibling_grants', 'sibling_evictions', 'window_trims', 'window_trim_bytes',
            'fixed_reads_deferred', 'forward_fill_attempts', 'forward_fill_fallbacks',
            'forward_extra_offered_bytes', 'forward_extra_retained_bytes', 'forward_extra_pages_first_hit')


def write(path, data):
    with path.open('xb', buffering=0) as f:
        assert f.write(data) == len(data), path
        os.fsync(f.fileno())


def measure(pool, phase, layout, pressure, order, files, fillers, build, reread, ascending):
    pool.mount(phase, '--read-only', '--active-worker-limit', '3')
    try:
        return on_mount(pool, layout, pressure, order, files, fillers, build, reread, ascending)
    finally:
        pool.export()


def on_mount(pool, layout, pressure, order, files, fillers, build, reread, ascending):
    assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
    assert order and len(order) % 2 == 0

    def snapshot():
        data = pool.status()['mounted_read_cache']
        assert data['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0, retired_activity_complete=True), data
        assert data['retained_bytes'] <= data['dataset_limit_bytes'], data
        assert data['history']['fixed_reads_pending'] == data['history']['pending_fills'] == 0, data
        [row] = data['datasets']
        assert row['dataset_id'] == ROOT and row['retained_bytes'] == data['retained_bytes'], data
        assert row['mount_activity'] == data['activity'], data
        return data

    def read(fd, at, size, expected):
        os.posix_fadvise(fd, at, size, os.POSIX_FADV_DONTNEED)
        start = time.monotonic_ns()
        got = os.pread(fd, size, at)
        elapsed = time.monotonic_ns() - start
        assert got == expected, (at, size, len(got), len(expected))
        return elapsed

    with ExitStack() as stack:
        def opened(path):
            fd = stack.enter_context(path.open('rb', buffering=0)).fileno()
            os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            return fd

        hot = opened(pool.file)
        assert os.pread(hot, PAGE, 0) == pool.payload
        resident = []
        if pressure:
            for path, data in fillers:
                fd = opened(path)
                assert os.pread(fd, FILLER_BYTES, 0) == data
                resident.append((fd, data))
        fds = [opened(path) for path, _ in files]
        before = snapshot()
        assert before['residency']['whole_files'] == (len(fillers) if pressure else 0) + 1, before
        assert not before['activity']['forward_fill_attempts'], before
        start_room = before['dataset_limit_bytes'] - before['retained_bytes']
        wanted = len(files) * 8 * PAGE
        assert (len(files) * PAGE < start_room < wanted if pressure else start_room >= wanted), start_room
        hot_ns, search_ns, follow_ns = [], [], []
        for step, index in enumerate(order):
            fd, data = fds[index], files[index][1]
            nearby = layout == 'nearby' or (layout == 'half' and step % 2 == 0)
            if ascending:
                offsets = (START, *NEAR) if nearby else (START, *FAR)
                if layout == 'descending':
                    offsets = tuple(reversed((START, *NEAR)))
                for at in offsets:
                    hot_ns.append(read(hot, 0, PAGE, pool.payload))
                    follow_ns.append(read(fd, at, PAGE, data[at:at + PAGE]))
            else:
                for _ in range(2):
                    hot_ns.append(read(hot, 0, PAGE, pool.payload))
                    search_ns.append(read(fd, START, PAGE, data[START:START + PAGE]))
                for at in (NEAR if nearby else FAR):
                    follow_ns.append(read(fd, at, PAGE, data[at:at + PAGE]))
        after = snapshot()
        reread_ns = 0
        reread_misses = 0
        if reread and pressure:
            # Reread in the original order, after the target timings.
            # Exact hits count; a miss can also change the replacement order.
            reread_ns = sum(read(fd, 0, len(data), data) for fd, data in resident)
            final = snapshot()
            reread_misses = final['activity']['misses'] - after['activity']['misses']
            reread_hits = final['activity']['hits'] - after['activity']['hits']
            assert reread_hits + reread_misses == len(resident), final
        assert os.pread(fds[0], PAGE, len(files[0][1]) - 97) == files[0][1][-97:]
        assert os.pread(fds[0], PAGE, len(files[0][1])) == b''

    delta = {key: after['activity'][key] - before['activity'][key] for key in ACTIVITY}
    installed, touched = delta['forward_extra_retained_bytes'], delta['forward_extra_pages_first_hit']
    assert 0 <= touched * PAGE <= installed <= delta['forward_extra_offered_bytes'], delta
    assert all(delta[key] == 0 for key in ('sibling_grants', 'sibling_evictions')), delta
    if build != 'trim' or not pressure:
        assert delta['window_trims'] == 0, delta
    if ascending:
        assert not any(delta[k] for k in ('evictions', 'window_trims', 'sibling_grants', 'sibling_evictions')), delta
        assert reread_misses == 0, (reread_misses, delta)
        if build == 'ascending' and layout in ('nearby', 'half'):
            assert touched > 0 and installed > 0, delta
        else:
            assert installed == touched == delta['forward_fill_attempts'] == 0, delta
    elif build != 'one-page':
        assert delta['forward_fill_attempts'] > 0 and installed > 0, delta
        assert 0 <= delta['forward_fill_fallbacks'] <= delta['forward_fill_attempts'], delta
        assert (touched == 0) == (layout == 'far'), delta
        if pressure:
            assert delta['forward_fill_fallbacks'] > 0, delta
    else:
        assert all(delta[key] == 0 for key in ACTIVITY if key.startswith('forward_')), delta

    def p95(values):
        return sorted(values)[(95 * len(values) - 1) // 100]

    return dict(room_bytes=start_room, file_count=len(files), follow_ns=sum(follow_ns),
                follow_p95_ns=p95(follow_ns), hot_p95_ns=p95(hot_ns),
                target_ns=sum(search_ns) + sum(follow_ns),
                resident_bytes=after['retained_bytes'], resident_windows=after['residency']['window_bytes'],
                reread_ns=reread_ns, reread_misses=reread_misses, activity=delta)


def main(args):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE and 1 <= args.rounds <= 8
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    count = 64
    arms = [('forward', args.forward), ('one-page', args.one_page)]
    if args.trim:
        arms.append(('trim', args.trim))
    if args.headroom:
        arms.append(('headroom', args.headroom))
    if args.ascending:
        arms = [('forward', args.forward), ('ascending', args.ascending)]
    layouts = ('nearby', 'half', 'far', 'descending') if args.ascending else ('nearby', 'half', 'far')
    with tempfile.TemporaryDirectory(prefix='fixed-forward-workload-', dir=args.scratch) as root, ExitStack() as stack:
        pool = Pool(args.forward, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(FRAME)
        pool.payload = random.Random(420).randbytes(3600)
        pool.seed()
        pool.mount('seed-files')
        files = [(pool.mnt / f'data-{i}', random.Random(i).randbytes(4 * FRAME + 97)) for i in range(count)]
        fillers = [(pool.mnt / f'fill-{i}', bytes([i]) * FILLER_BYTES) for i in range(160)]
        for path, data in files + fillers:
            write(path, data)
        pool.export()
        for trial in range(args.rounds):
            order = list(range(count))
            random.Random(124 + trial).shuffle(order)
            for pressure in ((False, True) if trial % 2 == 0 else (True, False)):
                for index in range(len(layouts)):
                    layout = layouts[(index + trial) % len(layouts)]
                    if args.headroom:
                        start = (trial + index + int(pressure)) % len(arms)
                        choices = arms[start:] + arms[:start]
                        if trial % 2:
                            choices = list(reversed(choices))
                    else:
                        choices = arms if (trial + index + int(pressure)) % 2 == 0 else reversed(arms)
                    for label, cli in choices:
                        if cli is None:
                            continue
                        pool.cli = cli
                        phase = f'{trial}-{layout}-{pressure}-{label}'
                        result = measure(pool, phase, layout, pressure, order, files, fillers, label,
                                         bool(args.trim or args.headroom or args.ascending), bool(args.ascending))
                        print(json.dumps(dict(build=label, round=trial, layout=layout, pressure=pressure, **result)), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    for key in ('forward', 'one_page', 'scratch'):
        p.add_argument(key, type=Path)
    p.add_argument('--rounds', type=int, default=4)
    variant = p.add_mutually_exclusive_group()
    variant.add_argument('--trim', type=Path, help='add a suffix-trim build and reread the cached files')
    variant.add_argument('--headroom', type=Path, help='add a demand-headroom build and reread the cached files')
    variant.add_argument('--ascending', type=Path, help='compare unique nearby reads with their pressure controls')
    args = p.parse_args()
    args.forward = args.forward.resolve(strict=True)
    args.one_page = None if args.one_page == Path('-') else args.one_page.resolve(strict=True)
    if args.trim:
        args.trim = args.trim.resolve(strict=True)
    if args.headroom:
        args.headroom = args.headroom.resolve(strict=True)
    if args.ascending:
        args.ascending = args.ascending.resolve(strict=True)
    args.scratch = args.scratch.resolve(strict=True)
    main(args)
