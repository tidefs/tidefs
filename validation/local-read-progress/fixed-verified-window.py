#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read exact nearby pages without issuing another cold member read."""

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
from run import Pool, configure, require_private_runtime

PAGE, CHUNK = 4096, 128 << 10
FILES = 24


def main(before, after, scratch, smoke):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    limit = 2 if smoke else FILES
    files = [random.Random(i).randbytes(3 * CHUNK + 97) for i in range(limit)]
    with tempfile.TemporaryDirectory(prefix='fixed-verified-window-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(before, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        pool.payload = b'The same owner serves this warm file.' * 100
        paths = [pool.mnt / f'data-{i}' for i in range(limit)]
        pool.seed()
        pool.mount('seed-files')
        for path, data in zip(paths, files):
            with path.open('xb', buffering=0) as writer:
                assert writer.write(data) == len(data)
                os.fsync(writer.fileno())
        pool.export()

        def read(fd, offset, expected):
            os.posix_fadvise(fd, offset, PAGE, os.POSIX_FADV_DONTNEED)
            start = time.monotonic_ns()
            data = os.pread(fd, PAGE, offset)
            elapsed = time.monotonic_ns() - start
            assert data == expected
            return elapsed

        def run(round_, label, layout):
            pool.cli = after if label == 'after' else before
            pool.mount(f'{round_}-{label}-{layout}', '--read-only', '--active-worker-limit', '3')
            assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
            candidate = label == 'after'
            spans = []
            with pool.file.open('rb', buffering=0) as hot:
                assert os.pread(hot.fileno(), PAGE, 0) == pool.payload
                state = pool.status()['mounted_read_cache']
                initial = state['activity']
                for file_index, (path, data) in enumerate(zip(paths, files), 1):
                    if layout == 'nearby':
                        offset, regions = CHUNK + PAGE, range(1, 8)
                    elif layout == 'boundary':
                        offset, regions = 2 * CHUNK - 2 * PAGE, range(1, 3)
                    else:
                        offset, regions = CHUNK + PAGE, ()
                    with path.open('rb', buffering=0) as handle:
                        fd = handle.fileno()
                        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
                        for _ in range(2 if layout != 'isolated' else 1):
                            read(hot.fileno(), 0, pool.payload)
                            spans.append(read(fd, offset, data[offset:offset + PAGE]))
                        if layout == 'boundary':
                            now = pool.status()['mounted_read_cache']
                            assert now['residency']['window_bytes'] == (2 if candidate else 1) * PAGE * file_index, now
                        for step in regions:
                            at = offset + step * PAGE
                            spans.append(read(fd, at, data[at:at + PAGE]))
                final = pool.status()['mounted_read_cache']
                activity = {key: final['activity'][key] - initial[key] for key in initial}
                hits, fills, misses = {
                    'nearby': (7 if candidate else 0, 1, 2 if candidate else 9),
                    'boundary': (1 if candidate else 0, 1, 3 if candidate else 4),
                    'isolated': (0, 0, 1),
                }[layout]
                fill_pages = ({'nearby': 8, 'boundary': 2, 'isolated': 0}[layout] if candidate else fills)
                expected = dict(window_hits=hits * limit, window_fills=fills * limit,
                                misses=misses * limit, window_fill_bytes=fill_pages * PAGE * limit)
                assert all(activity[key] == value for key, value in expected.items()), (label, layout, activity, expected)
                assert final['history']['fixed_reads_pending'] == final['history']['pending_fills'] == 0, final
                assert state['residency']['window_bytes'] == 0, state
                assert final['residency']['window_bytes'] == expected['window_fill_bytes'], final
                assert final['retained_bytes'] >= sum(final['residency'][k] for k in
                                                     ('window_bytes', 'whole_file_bytes', 'table_bytes')), final
                if layout == 'boundary':
                    with paths[-1].open('rb', buffering=0) as last:
                        assert os.pread(last.fileno(), PAGE, 3 * CHUNK) == files[-1][3 * CHUNK:]
                        assert os.pread(last.fileno(), PAGE, len(files[-1])) == b''
            pool.export()
            print(json.dumps(dict(build=label, layout=layout, round=round_, files=limit, **expected,
                                  read_ns=sum(spans), p95_ns=sorted(spans)[(95 * len(spans) - 1) // 100])), flush=True)

        for label in ('before', 'after') if after else ('before',):
            run(0, label, 'boundary')
        for round_ in range(1 if smoke else 4):
            for layout in ('nearby', 'isolated'):
                for label in (('before', 'after') if round_ % 2 == 0 else ('after', 'before')) if after else ('before',):
                    run(round_, label, layout)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('before', 'after', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--smoke', action='store_true')
    args = parser.parse_args()
    main(args.before.resolve(strict=True), None if args.after == Path('-') else args.after.resolve(strict=True), args.scratch.resolve(strict=True), args.smoke)
