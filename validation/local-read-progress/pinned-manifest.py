#!/usr/bin/env python3
"""Count member reads on the fixed direct-read worker path."""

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


def worker_reads(owner):
    threads = Path('/proc', str(owner.pid), 'task')
    workers = [task for task in threads.iterdir()
               if (task / 'comm').read_text().startswith('tidefs-read-')]
    assert len(workers) == 2, workers
    return sum(int(line.split()[1]) for task in workers
               for line in (task / 'io').read_text().splitlines() if line.startswith('syscr:'))


def main(cli, scratch, reference):
    require_private_runtime()
    configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    span = 256 << 10
    data = random.Random(424).randbytes(64 * span)
    with tempfile.TemporaryDirectory(prefix='pinned-manifest-', dir=scratch) as work, ExitStack() as stack:
        pool = Pool(cli, Path(work) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('seed-large')
        path = pool.mnt / 'large'
        with path.open('xb', buffering=0) as writer:
            for i in range(0, len(data), 4 * span):
                assert writer.write(data[i:i + 4 * span]) == 4 * span
            os.fsync(writer.fileno())
        pool.export()
        pool.mount('read-only', '--read-only', '--options', 'noatime', '--active-worker-limit', '3')
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        with ExitStack() as readers:
            buf = readers.enter_context(mmap.mmap(-1, span))
            direct = os.open(path, os.O_RDONLY | os.O_DIRECT)
            readers.callback(os.close, direct)

            def read(i):
                offset = (17 * i % 64) * span
                assert os.preadv(direct, [buf], offset) == span
                assert buf[:] == data[offset:offset + span]

            read(0)
            before = pool.activity()
            start = worker_reads(pool.owner)
            for i in range(1, 65):
                read(i)
            requests = worker_reads(pool.owner) - start
            after = pool.activity()
            assert all(after[k] - before[k] == want for k, want in (
                ('fixed_reads_deferred', 64), ('fixed_reads_inline_busy', 0),
                ('fixed_reads_inline_unavailable', 0), ('fills', 0), ('window_fills', 0),
            )), (before, after)
            if reference is not None:
                assert requests < reference, (requests, reference)
            print(json.dumps(dict(direct_requests=64, worker_read_syscalls=requests)), flush=True)
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', type=int)
    args = parser.parse_args()
    assert __debug__
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.reference)
