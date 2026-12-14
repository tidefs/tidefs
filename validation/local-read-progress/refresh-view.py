#!/usr/bin/env python3
"""Check that a mounted direct handle resumes worker reads after sync."""

import argparse
from contextlib import ExitStack
import json
import mmap
import os
from pathlib import Path
import random
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, require_private_runtime


def main(cli, scratch, refreshed):
    require_private_runtime()
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    size = 256 << 10
    initial = random.Random(420).randbytes(4 * size)
    start = size + 17
    patch = b'new bytes on the same handle'
    expected = initial[:start] + patch + initial[start + len(patch):]
    with tempfile.TemporaryDirectory(prefix='refresh-view-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(cli, Path(work) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('seed-large')
        large = pool.mnt / 'large'
        with large.open('xb', buffering=0) as writer:
            assert writer.write(initial) == len(initial)
            os.fsync(writer.fileno())
        pool.export()
        pool.mount('writable', '--options', 'noatime', '--active-worker-limit', '3')
        assert not os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        assert os.statvfs(pool.mnt).f_flag & os.ST_NOATIME
        with ExitStack() as handles:
            writer = handles.enter_context(large.open('r+b', buffering=0)).fileno()
            buf = handles.enter_context(mmap.mmap(-1, size))
            direct = os.open(large, os.O_RDONLY | os.O_DIRECT)
            handles.callback(os.close, direct)

            def read(phase, content, expect_worker):
                before = pool.activity()
                assert os.preadv(direct, [buf], size) == size
                assert buf[:] == content[size:2 * size], phase
                after = pool.activity()
                delta = {key: after[key] - before[key] for key in before}
                assert (delta['fixed_reads_deferred'], delta['fixed_reads_inline_unavailable']) == (
                    int(expect_worker), int(not expect_worker),
                ), (phase, delta)
                assert delta['fixed_reads_inline_busy'] == delta['fills'] == 0
                return expect_worker

            assert os.pwrite(writer, patch, start) == len(patch)
            dirty = read('dirty', expected, False)
            os.fsync(writer)
            synced = read('synced', expected, refreshed)
            assert pool.status()['mounted_read_cache']['history']['fixed_reads_pending'] == 0
        pool.export()
        pool.mount('reopen', '--read-only')
        assert large.read_bytes() == expected
        pool.export()
        print(json.dumps(dict(dirty_worker=dirty, synced_worker=synced, exact_reopen=True)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--refreshed', action='store_true')
    args = parser.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.refreshed)
