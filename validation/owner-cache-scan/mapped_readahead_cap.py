#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare default and reduced Linux readahead on a disposable FUSE mount."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import random
import tempfile

from concurrent_warm import cpu_steal, seed, tide_mount
from fixed_remount_timing import verify
from mapped_read_advice import FILES, PAGE, WIDTH, access, sample, scan
from warm_timing import tracer

BDI = Path('/sys/class/bdi')
CONNECTIONS = Path('/sys/fs/fuse/connections')


def new_carrier_readahead(mounted, prior_devices):
    device = mounted.stat().st_dev
    major, minor = os.major(device), os.minor(device)
    directory = BDI / f'{major}:{minor}'
    assert major == 0 and list(CONNECTIONS.iterdir()) == [CONNECTIONS / str(minor)]
    assert directory not in prior_devices and directory in set(BDI.iterdir()), directory
    return directory / 'read_ahead_kb'


@contextmanager
def readahead(knob, value):
    previous = knob.read_text()
    if int(previous) == value:
        yield
        assert knob.read_text() == previous
        return
    try:
        knob.write_text(f'{value}\n')
        assert int(knob.read_text()) == value
        yield
        assert int(knob.read_text()) == value
    finally:
        knob.write_text(previous)
        assert knob.read_text() == previous


def run(cli, scratch, rounds):
    scan.require_private_runtime()
    scan.configure('one')
    assert not list(CONNECTIONS.iterdir()), 'expected no unrelated FUSE connections'
    bodies = [scan.data(i) for i in range(FILES)]
    with tempfile.TemporaryDirectory(prefix='mapped-readahead-cap-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                seed(mounted, bodies)
            prior_devices = set(BDI.iterdir())
            with tide_mount(pool, 'measure', '--read-only') as mounted, tracer(False) as trace:
                assert os.statvfs(mounted).f_flag & os.ST_RDONLY
                knob = new_carrier_readahead(mounted, prior_devices)
                original = int(knob.read_text())
                assert original == 128, ('unexpected baseline readahead', original)
                (trace / 'events/fuse/fuse_request_send/filter').write_text('opcode == 15\n')
                _, _, before = sample(pool)
                for i, body in enumerate(bodies):
                    with (mounted / f'entry-{i}').open('rb', buffering=0) as reader:
                        os.posix_fadvise(reader.fileno(), 0, WIDTH, os.POSIX_FADV_RANDOM)
                        assert os.pread(reader.fileno(), WIDTH, 0) == body
                _, _, after = sample(pool)
                assert after['fills'] - before['fills'] == FILES
                full = tuple(range(0, WIDTH, PAGE))
                for trial in range(rounds):
                    rng = random.Random(trial)
                    offsets = dict(sparse=[(rng.choice(full[2:-2]),) for _ in bodies],
                                   sequential=[full] * len(bodies))
                    patterns = ('sparse', 'sequential') if trial % 2 == 0 else ('sequential', 'sparse')
                    for pattern in patterns:
                        caps = (original, 16) if (trial + int(pattern == 'sequential')) % 2 == 0 else (16, original)
                        for cap in caps:
                            with readahead(knob, cap):
                                steal, ticks = cpu_steal()['cpu']
                                first = access(pool, trace, bodies, offsets[pattern], 'default', True)
                                warm = access(pool, trace, bodies, offsets[pattern], 'default', False)
                                end_steal, end_ticks = cpu_steal()['cpu']
                            print(json.dumps(dict(round=trial, pattern=pattern, readahead_kib=cap,
                                                  first=first, warm=warm, cpu_ticks=end_ticks - ticks,
                                                  steal_ticks=end_steal - steal)), flush=True)
                assert int(knob.read_text()) == original
            assert not knob.exists() and not list(CONNECTIONS.iterdir())
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                # A fresh import uses the unmodified mount default.
                assert int(new_carrier_readahead(mounted, prior_devices).read_text()) == original
                verify(mounted, bodies)
        finally:
            pool.close()
    print(json.dumps(dict(verified_files=FILES)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('tidefs', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--rounds', choices=(1, 4), type=int, default=4)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds)
