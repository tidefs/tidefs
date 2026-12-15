#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check scan protection, adaptation, and refill accounting on a fixed root."""

import argparse
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import tempfile

spec = importlib.util.spec_from_file_location('xattr', Path(__file__).with_name('xattr-scan-reference.py'))
xattr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(xattr)
workload = xattr.workload
HISTORY_BYTES = 4096


def main(cli, scratch):
    workload.require_private_runtime()
    policy = workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='inode-repeat-placement-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('populate', '--options', 'noatime')
        xattr.seed(pool.mnt)
        paths = [pool.mnt / 'attrs' / str(i) for i in range(xattr.HOT + xattr.COLD)]

        def report():
            info = pool.status()['mounted_inode_cache']
            now = info['residency']
            charged = sum(now[k] for k in ('record_bytes', 'table_bytes', 'history_bytes', 'refusal_history_bytes'))
            assert charged <= info['retained_bytes'] <= info['dataset_limit_bytes'], info
            return info

        def read(indices):
            for i in indices:
                assert os.getxattr(paths[i], xattr.KEY) == xattr.expected(i), i

        def pass_over(indices, hits, exchanges):
            before = report()['activity']
            read(indices)
            after = report()['activity']
            assert after['hits'] - before['hits'] == hits, (before, after)
            assert after['pressure_replacements'] - before['pressure_replacements'] == exchanges, (before, after)

        assert report()['residency']['refusal_history_bytes'] == 0
        pool.export()
        pool.mount('fixed', '--read-only', '--options', 'noatime')
        assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
        assert report()['activity']['pressure_replacements'] == 0
        hot = range(xattr.HOT)
        scan = range(xattr.HOT, len(paths))
        shifted = range(len(paths) - xattr.HOT, len(paths))
        read(hot)
        pass_over(hot, len(hot), 0)
        before = report()['activity']['pressure_replacements']
        read(scan)
        assert report()['activity']['pressure_replacements'] == before
        pass_over(hot, len(hot), 0)
        pass_over(shifted, 0, len(shifted))
        pass_over(shifted, len(shifted), 0)
        pass_over(hot, len(hot), 0)
        assert report()['residency']['refusal_history_bytes'] == HISTORY_BYTES
        assert f'refusal_history_bytes={HISTORY_BYTES}' in pool.status(text=True)
        pool.export()

        (policy / 'limit').write_text('0\n')
        pool.mount('bypassed', '--read-only', '--options', 'noatime')
        read(hot)
        assert report()['retained_bytes'] == 0
        assert report()['residency']['refusal_history_bytes'] == 0
        pool.export()
        (policy / 'limit').write_text('1\n')
        pool.mount('fresh', '--read-only', '--options', 'noatime')
        fresh = report()
        # Mount readiness may already have looked up the root. The first
        # pass over old file names must still be cold and not spend old hints.
        assert fresh['activity']['pressure_replacements'] == 0
        read(range(len(paths)))
        assert report()['activity']['pressure_replacements'] == 0
        assert report()['residency']['refusal_history_bytes'] == HISTORY_BYTES
        pool.export()
        print(json.dumps(dict(old_set_hits=len(hot), shifted_set_hits=len(shifted),
                              old_set_hits_after_shift=len(hot), history_bytes=HISTORY_BYTES,
                              writable_uncharged=True, bypass_uncharged=True, fresh_import_cold=True)), flush=True)


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    args = p.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
