#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare repeated strict directory listings with and without large inode xattrs."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import statistics
import sys
import tempfile
import time

fixture = Path(__file__).resolve().parents[1] / 'mounted-ram-admission'
sys.path.insert(0, str(fixture))
from run import Pool, configure, require_private_runtime

spec = importlib.util.spec_from_file_location('fixed_listing', fixture / 'fixed-listing.py')
fixed_listing = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixed_listing)


def main(base, candidate, scratch, rounds, entries, passes):
    require_private_runtime()
    configure('one')
    names = {f'entry-{i:05d}-' + 'x' * 84 for i in range(entries)}
    values = {f'user.body{i}': random.Random(i).randbytes(48 << 10) for i in range(8)}
    opts = ('--coherency', 'strict', '--options', 'noatime')
    with tempfile.TemporaryDirectory(prefix='directory-kind-', dir=scratch) as root, ExitStack() as stack:
        pool = Pool(base, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        # Creation publishes metadata versions; allow room for the whole
        # fixture before either reader mounts the same member.
        with pool.member.open('xb') as member:
            member.truncate(2 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount',
                 '--devices', pool.member)
        pool.mount('populate', *opts)
        dirs = {kind: pool.mnt / kind for kind in ('plain', 'heavy')}
        for path in dirs.values():
            path.mkdir()
            for name in sorted(names):
                (path / name).touch(exist_ok=False)
        for key, value in values.items():
            os.setxattr(dirs['heavy'], key, value, flags=os.XATTR_CREATE)
        pool.export()

        def activity():
            row = pool.status()['mounted_inode_cache']
            assert row['retained_bytes'] <= row['dataset_limit_bytes'], row
            return row['activity'], row['retained_bytes']

        def list_batch(kind, seq, build):
            path = dirs[kind]
            with_fds = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
            try:
                before, _ = activity()
                samples = []
                for _ in range(passes):
                    # os.listdir(fd) opens a separate stream and starts at zero.
                    start = time.monotonic_ns()
                    listed = os.listdir(with_fds)
                    samples.append(time.monotonic_ns() - start)
                    assert len(listed) == entries and set(listed) == names, (kind, seq, build)
                after, charge = activity()
            finally:
                os.close(with_fds)
            assert after['hits'] > before['hits'], (before, after)
            samples.sort()
            print(json.dumps(dict(round=seq, build=build, kind=kind, entries=entries, lists=passes,
                                  p50_ns=statistics.median(samples), p95_ns=samples[(95 * passes - 1)//100],
                                  syscall_total_ns=sum(samples), inode_hits=after['hits'] - before['hits'],
                                  inode_misses=after['misses'] - before['misses'], retained_bytes=charge)), flush=True)

        for seq in range(rounds):
            order = (('before', base), ('candidate', candidate))
            for build, cli in (order if seq % 2 == 0 else reversed(order)):
                pool.cli = cli
                pool.mount(f'{seq}-{build}', '--read-only', *opts)
                for key, value in values.items():
                    assert os.getxattr(dirs['heavy'], key) == value
                for kind in (('plain', 'heavy') if seq % 2 == 0 else ('heavy', 'plain')):
                    fixed_listing.check_cookies(dirs[kind], names)
                    list_batch(kind, seq, build)
                pool.export()

        pool.cli = candidate
        pool.mount('writable', *opts)
        old = min(names)
        (dirs['heavy'] / old).rename(dirs['heavy'] / 'renamed')
        changed = names - {old} | {'renamed'}
        fixed_listing.check_cookies(dirs['heavy'], changed)
        pool.export()
        pool.mount('reimport', '--read-only', *opts)
        fixed_listing.check_cookies(dirs['heavy'], changed)
        for key, value in values.items():
            assert os.getxattr(dirs['heavy'], key) == value
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('baseline', 'candidate', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 13), default=8)
    parser.add_argument('--entries', type=int, choices=(512, 2048), default=2048)
    parser.add_argument('--passes', type=int, choices=range(1, 33), default=16)
    args = parser.parse_args()
    assert __debug__ and sys.platform == 'linux'
    main(args.baseline.resolve(strict=True), args.candidate.resolve(strict=True), args.scratch.resolve(strict=True),
         args.rounds, args.entries, args.passes)
