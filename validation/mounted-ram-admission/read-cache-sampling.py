#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check read-cache sample coverage through the live Pool status command."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile

from run import Pool, configure, mounted, require_private_runtime


def check(pool, phase, mounts, admission):
    status = pool.status()
    assert status['mounted_cache_host_admission'] == admission, status
    report = status['mounted_read_cache']
    sampling = dict(sampled_mounts=mounts, unavailable_mounts=0, retired_activity_complete=True)
    assert report['sampling'] == sampling, report
    assert all(report[k] is not None for k in ('activity', 'residency', 'history')), report
    text = pool.status(text=True)
    fields = ' '.join(f'{k}={str(v).lower()}' for k, v in sampling.items())
    assert f'cache sampling: {fields}\n' in text, text
    assert f'mounted cache host admission: {admission}\n' in text, text
    print(json.dumps(dict(phase=phase, sampling=sampling, retained_bytes=report['retained_bytes'],
                          admission=admission, hits=report['activity']['hits'])), flush=True)
    return report


def run(cli, scratch):
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='cache-sampling-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool, peer = Pool(cli, work / 'admitted', b'a'), Pool(cli, work / 'bypassed', b'b')
        stack.callback(pool.close)
        stack.callback(peer.close)
        pool.seed()
        peer.seed()
        pool.mount('seed-child', '--options', 'noatime')
        child = pool.name + '/child'
        count = json.loads(pool.ctl('dataset', 'create', 'filesystem', child, '--json'))
        child_mount = Path(count['mountpoint'])
        assert mounted(child_mount)
        child_file = child_mount / 'payload'
        with child_file.open('wb', buffering=0) as f:
            assert f.write(b'child') == 5
        pool.export()

        configure('one')
        pool.mount('admitted', '--options', 'noatime')
        if mounted(child_mount):
            pool.ctl('fs', 'umount', child)
        report = check(pool, 'empty root', 1, 'reserved')
        assert report['retained_bytes'] == 0 and not report['datasets'], report
        with pool.file.open('rb', buffering=0) as f:
            assert f.read() == pool.payload
            os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
            assert os.pread(f.fileno(), len(pool.payload), 0) == pool.payload
            root_report = check(pool, 'warm root', 1, 'reserved')
            assert root_report['activity']['hits'] == 1, root_report
            assert root_report['retained_bytes'] >= len(pool.payload), root_report

        pool.ctl('fs', 'mount', child, child_mount)
        assert mounted(child_mount)
        check(pool, 'root and empty child', 2, 'reserved')
        with child_file.open('rb', buffering=0) as f:
            assert f.read() == b'child'
            warm = check(pool, 'root and warm child', 2, 'reserved')
            assert len(warm['datasets']) == 2, warm
        pool.ctl('fs', 'umount', child)
        assert not mounted(child_mount)
        detached = check(pool, 'child detached', 1, 'reserved')
        assert detached['activity'] == warm['activity'], (detached, warm)
        assert detached['retained_bytes'] == root_report['retained_bytes'], detached

        peer.mount('bypassed', '--options', 'noatime')
        assert peer.file.read_bytes() == peer.payload
        bypassed = check(peer, 'other Pool bypasses', 1, 'bypassed')
        assert bypassed['retained_bytes'] == 0 and bypassed['limit_bytes'] == 0, bypassed
        assert check(pool, 'first Pool unchanged', 1, 'reserved')['activity'] == detached['activity']
        peer.export()
        sp.run(['umount', '--no-canonicalize', pool.mnt], check=True, timeout=15)
        pool.ctl('fs', 'umount', pool.name + '/root')
        unmounted = check(pool, 'owner without mounts', 0, 'reserved')
        assert unmounted['retained_bytes'] == 0 and unmounted['activity'] == detached['activity'], unmounted
        pool.export()
        pool.mount('fresh', '--read-only')
        if mounted(child_mount):
            pool.ctl('fs', 'umount', child)
        fresh = check(pool, 'fresh import', 1, 'reserved')
        assert fresh['retained_bytes'] == 0 and fresh['activity']['hits'] == 0, fresh
        pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    assert __debug__
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True))
