#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the same read-only mixed workload on TideFS, OpenZFS, and two CephFS clients."""

import argparse
from contextlib import contextmanager, ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import subprocess as sp
import tempfile
import time

spec = importlib.util.spec_from_file_location('overflow', Path(__file__).with_name('fixed-overflow-compare.py'))
workload = importlib.util.module_from_spec(spec)
spec.loader.exec_module(workload)


@contextmanager
def ceph_mount(runtime, mountpoint, kernel, writable=False, *, object_cache_bytes=None):
    assert object_cache_bytes is None or (not kernel and not writable)
    user = 'seed' if writable else 'bench'
    flags = 'noatime,' + ('rw' if writable else 'ro')
    fuse = None
    try:
        if kernel:
            fsid = (runtime / 'fsid').read_text().strip()
            workload.command('mount', '-t', 'ceph', f'{user}@{fsid}.qa=/', mountpoint, '-o',
                             f'{flags},conf={runtime}/ceph.conf,secretfile={runtime}/{user}.secret,'
                             'mon_addr=127.0.0.1:3300,ms_mode=secure,mount_timeout=15')
        else:
            log = runtime / 'ceph-fuse.log'
            cache = [] if object_cache_bytes is None else [f'--client_oc_size={object_cache_bytes}']
            with log.open('wb') as out:
                fuse = sp.Popen(['ceph-fuse', '-f', '-c', runtime / 'ceph.conf', '--id', user,
                                 '-k', runtime / f'{user}.keyring', '--client_fs', 'qa',
                                 *cache, '-o', flags, mountpoint], stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline and fuse.poll() is None:
                if sp.run(['mountpoint', '-q', mountpoint], timeout=3).returncode == 0:
                    break
                time.sleep(.025)
            else:
                raise AssertionError(log.read_text())
        expected = 'ceph' if kernel else 'fuse.ceph-fuse'
        assert workload.command('findmnt', '-rn', '-M', mountpoint, '-o', 'FSTYPE') == expected
        assert bool(os.statvfs(mountpoint).f_flag & os.ST_RDONLY) != writable
        yield mountpoint
    finally:
        try:
            if sp.run(['mountpoint', '-q', mountpoint], timeout=5).returncode == 0:
                workload.command('umount', mountpoint)
        finally:
            if fuse and fuse.poll() is None:
                fuse.terminate()
                try:
                    fuse.wait(timeout=10)
                except sp.TimeoutExpired:
                    fuse.kill()
                    fuse.wait(timeout=10)
                    raise


def main(args):
    workload.require_private_runtime()
    assert os.readlink('/proc/self/ns/net') != os.readlink('/proc/1/ns/net')
    assert os.sysconf('SC_PAGE_SIZE') == workload.PAGE and 1 <= args.rounds <= 8
    assert not workload.command('zpool', 'list', '-H', '-o', 'name'), 'expected no unrelated ZFS pools'
    compare_widths = args.chunk_widths or args.warm_residency
    workload.configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    count = 128
    chunk = workload.CHUNK
    body = random.Random(421).randbytes(count * chunk)
    parked = () if compare_widths else workload.PARKED
    files = [*parked, ('cold', body)]
    order = list(range(count))
    widths = (128 << 10, 32 << 10) if compare_widths else (chunk,)
    with tempfile.TemporaryDirectory(prefix='fixed-ceph-reference-', dir=args.runtime) as scratch, ExitStack() as stack:
        work = Path(scratch)
        carriers = {}

        @contextmanager
        def mounted_tide(pool, phase):
            pool.mount(phase, '--read-only', '--active-worker-limit', '3')
            try:
                yield pool.mnt
            finally:
                pool.export()

        for width in widths:
            suffix = f'-{width // 1024}k' if compare_widths else ''
            tide = workload.Pool(args.tidefs, work / f'tidefs{suffix}', b's')
            stack.callback(tide.close)
            tide.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(width)
            tide.payload = workload.HOT
            tide.seed()
            tide.mount('populate')
            workload.seed(tide.mnt, files)
            tide.export()
            del tide.env['TIDEFS_CONTENT_CHUNK_SIZE']
            zfs = stack.enter_context(workload.opened_reference(work / f'zfs{suffix}', files, width))
            carriers[f'tidefs{suffix}'] = (lambda phase, p=tide: mounted_tide(p, phase), tide, width, None)
            carriers[f'openzfs{suffix}'] = (zfs, None, width, workload.arc)

        ceph = work / 'ceph'
        ceph.mkdir()
        with ceph_mount(args.runtime, ceph, kernel=False, writable=True) as root:
            workload.seed(root, [('payload', workload.HOT), *files])
            layout = os.getxattr(root / 'cold', 'ceph.file.layout').decode() if compare_widths else None
        if layout:
            print(json.dumps(dict(ceph_file_layout=layout)), flush=True)

        def no_counters():
            # ARC and owner-cache counters don't measure CephFS client I/O.
            return {}

        for label, kernel in [('ceph-kernel', True), ('ceph-fuse', False)]:
            carriers[label] = (lambda _, k=kernel: ceph_mount(args.runtime, ceph, kernel=k), None, None, no_counters)

        labels = list(carriers)
        for seq in range(args.rounds):
            if compare_widths:
                random.Random(422 + seq).shuffle(order)
            elif seq == 0:
                random.Random(422).shuffle(order)
            offsets = [(part * chunk) + workload.PAGE for part in order]
            conditions = ((True, True), (True, False)) if args.warm_residency else ((False, True), (True, True))
            for mixed, discard in (conditions if seq % 2 == 0 else reversed(conditions)):
                start = (seq + int(discard if args.warm_residency else mixed)) % len(labels)
                for label in labels[start:] + labels[:start]:
                    phase = f'{seq}-{mixed}-{discard}-{label}'
                    mount, pool, width, counters = carriers[label]
                    with mount(phase) as root:
                        if layout is not None and label.startswith('ceph-'):
                            assert os.getxattr(root / 'cold', 'ceph.file.layout').decode() == layout
                        result = workload.measure(root, pool, body, offsets, mixed,
                                                  parked_files=parked, reference_counters=counters,
                                                  discard_warm=discard)
                        if pool and compare_widths:
                            status = pool.status()
                            result['pinned_manifest'] = status['mounted_direct_manifest_cache']['pool']
                    if pool:
                        deferred = result['activity'].get('fixed_reads_deferred', 0)
                        if mixed and discard:
                            assert 0 < deferred <= count, result
                        else:
                            assert deferred == 0, result
                        if compare_widths:
                            manifest = result['pinned_manifest']
                            # The cold reader closed in measure; counters remain, the charge does not.
                            assert manifest['retained_bytes'] == manifest['retained_entries'] == 0, manifest
                            assert manifest['fills'] == int(deferred > 0), manifest
                            assert manifest['hits'] == max(0, deferred - 1), manifest
                    extra = dict(width_kib=width // 1024 if width else None) if compare_widths else {}
                    if args.warm_residency:
                        extra['warm_discard_advice'] = discard
                    print(json.dumps(dict(build=label, mixed=mixed, count=count, round=seq,
                                          **extra, **result)), flush=True)
        assert not workload.command('zpool', 'list', '-H', '-o', 'name'), 'reference remains imported'


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('runtime', type=Path)
    p.add_argument('--rounds', type=int, default=4)
    mode = p.add_mutually_exclusive_group()
    mode.add_argument('--chunk-widths', action='store_true', help='compare 128 and 32 KiB TideFS and OpenZFS settings')
    mode.add_argument('--warm-residency', action='store_true', help='compare mixed reads with and without warm-page discard advice')
    args = p.parse_args()
    for name in ('tidefs', 'runtime'):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    main(args)
