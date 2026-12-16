#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Rotate the same warm-return scan across four disposable mounted carriers."""

import argparse
from contextlib import contextmanager, ExitStack
import importlib.util
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


HERE = Path(__file__).resolve().parent
scan = load('owner_scan', HERE / 'run.py')
reference = load('writable_reference', HERE.parent / 'local-read-progress' / 'writable-reopen-reference.py')
CARRIERS = ('tidefs', 'openzfs', 'ceph-fuse', 'ceph-kernel')
LENGTHS = (scan.HOT, scan.MAX_SCAN)


def verify(root):
    for i in range(scan.HOT + scan.MAX_SCAN):
        assert (root / f'entry-{i}').read_bytes() == scan.data(i), (root, i)


@contextmanager
def tidefs_mount(pool, tag, read_only=False):
    options = ('--read-only',) if read_only else ('--options', 'noatime')
    pool.mount(tag, *options)
    try:
        yield pool.mnt
    finally:
        pool.export()


@contextmanager
def zfs_mount(pool, member, point, read_only=False):
    options = ('-o', 'readonly=on') if read_only else ()
    scan.zpool('import', '-d', member, '-o', 'cachefile=none', *options, pool)
    try:
        yield point
    finally:
        reference.export_zfs(pool, point)


def ceph_config(socket):
    out = sp.check_output(['ceph', '--admin-daemon', str(socket), 'config', 'get', 'client_oc_size'],
                          text=True, timeout=12)
    return int(json.loads(out)['client_oc_size'])


def run(cli, runtime, rounds):
    scan.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert os.sysconf('SC_PAGE_SIZE') == 4096
    assert not scan.zpool('list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    scan.configure('one')
    with tempfile.TemporaryDirectory(prefix='rotated-owner-scan-', dir=runtime) as scratch, ExitStack() as cleanup:
        work = Path(scratch)
        pool = scan.Pool(cli, work / 'tidefs', b'x')
        cleanup.callback(pool.close)
        with pool.member.open('xb') as f:
            f.truncate(1 << 30)
        pool.ctl('pool', 'create', pool.name, '--file-devices', '--no-mount', '--devices', pool.member)
        with tidefs_mount(pool, 'seed') as mounted:
            scan.seed(mounted / 'scan')
        zfs_dir, fuse_point, kernel_point = (work / name for name in ('zfs', 'ceph-fuse', 'ceph-kernel'))
        for path in (zfs_dir, fuse_point, kernel_point):
            path.mkdir()
        with reference.reference(zfs_dir) as (zfs, member, zfs_point):
            scan.seed(zfs_point / 'scan')
        with reference.ceph_mount(runtime, fuse_point, kernel=False, writable=True) as mounted:
            scan.seed(mounted / 'scan')
        for trial in range(rounds):
            for i, count in enumerate(LENGTHS if trial % 2 == 0 else LENGTHS[::-1]):
                shift = (trial + 2 * i) % len(CARRIERS)
                for carrier in CARRIERS[shift:] + CARRIERS[:shift]:
                    if carrier == 'tidefs':
                        with tidefs_mount(pool, f'{trial}-{count}') as mounted:
                            def stats():
                                return scan.tide_stats(pool)
                            assert stats()['retained_bytes'] == 0
                            scan.measure(mounted / 'scan', carrier, trial, count, stats,
                                         verify_protection=True, verify_reuse=False)
                    elif carrier == 'openzfs':
                        with zfs_mount(zfs, member, zfs_point) as mounted:
                            scan.measure(mounted / 'scan', carrier, trial, count, scan.arc_stats)
                    else:
                        kernel = carrier == 'ceph-kernel'
                        point = kernel_point if kernel else fuse_point
                        with reference.ceph_mount(runtime, point, kernel=kernel) as mounted:
                            socket = runtime / 'client.bench.asok'
                            if not kernel:
                                assert socket.is_socket(), socket
                                print(json.dumps(dict(carrier=carrier, trial=trial, scan_files=count,
                                                      client_oc_size=ceph_config(socket))), flush=True)
                            scan.measure(mounted / 'scan', carrier, trial, count,
                                         (lambda: {}) if kernel else (lambda: scan.ceph_stats(socket)))
        with tidefs_mount(pool, 'verify', read_only=True) as mounted:
            verify(mounted / 'scan')
        with zfs_mount(zfs, member, zfs_point, read_only=True) as mounted:
            verify(mounted / 'scan')
        for point, kernel in ((fuse_point, False), (kernel_point, True)):
            with reference.ceph_mount(runtime, point, kernel=kernel) as mounted:
                verify(mounted / 'scan')
    assert not scan.zpool('list', '-H', '-o', 'name')
    print(json.dumps(dict(verified_files=len(CARRIERS) * (scan.HOT + scan.MAX_SCAN))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('ceph_runtime', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    args = parser.parse_args()
    assert __debug__
    run(args.tidefs.resolve(strict=True), args.ceph_runtime.resolve(strict=True), args.rounds)
