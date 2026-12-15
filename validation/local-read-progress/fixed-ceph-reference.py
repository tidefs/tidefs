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
def ceph_mount(runtime, mountpoint, kernel, writable=False):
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
            with log.open('wb') as out:
                fuse = sp.Popen(['ceph-fuse', '-f', '-c', runtime / 'ceph.conf', '--id', user,
                                 '-k', runtime / f'{user}.keyring', '--client_fs', 'qa',
                                 '-o', flags, mountpoint], stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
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
    workload.configure('one')
    workers = Path('/run/tidefs/worker-slots')
    workers.mkdir(mode=0o755)
    (workers / 'limit').write_text('3\n')
    for i in range(3):
        (workers / f'slot-{i}').touch(exist_ok=False)
    count = 128
    chunk = workload.CHUNK
    body = random.Random(421).randbytes(count * chunk)
    files = [*workload.PARKED, ('cold', body)]
    order = list(range(count))
    random.Random(422).shuffle(order)
    offsets = [(part * chunk) + workload.PAGE for part in order]
    with tempfile.TemporaryDirectory(prefix='fixed-ceph-reference-', dir=args.runtime) as scratch, ExitStack() as stack:
        work = Path(scratch)
        tide = workload.Pool(args.tidefs, work / 'tidefs', b's')
        stack.callback(tide.close)
        tide.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(chunk)
        tide.payload = workload.HOT
        tide.seed()
        tide.mount('populate')
        workload.seed(tide.mnt, files)
        tide.export()
        zfs = stack.enter_context(workload.opened_reference(work / 'zfs', files))
        ceph = work / 'ceph'
        ceph.mkdir()
        with ceph_mount(args.runtime, ceph, kernel=False, writable=True) as root:
            workload.seed(root, [('payload', workload.HOT), *files])

        @contextmanager
        def mounted_tide(phase):
            tide.mount(phase, '--read-only', '--active-worker-limit', '3')
            try:
                yield tide.mnt
            finally:
                tide.export()

        def no_counters():
            # ARC and owner-cache counters don't measure CephFS client I/O.
            return {}

        labels = ('tidefs', 'openzfs', 'ceph-kernel', 'ceph-fuse')
        for seq in range(args.rounds):
            for mixed in ((False, True) if seq % 2 == 0 else (True, False)):
                start = (seq + int(mixed)) % len(labels)
                for label in labels[start:] + labels[:start]:
                    phase = f'{seq}-{mixed}-{label}'
                    if label == 'tidefs':
                        carrier = mounted_tide(phase)
                    elif label == 'openzfs':
                        carrier = zfs(phase)
                    else:
                        carrier = ceph_mount(args.runtime, ceph, kernel=label == 'ceph-kernel')
                    with carrier as root:
                        pool = tide if label == 'tidefs' else None
                        counters = workload.arc if label == 'openzfs' else no_counters
                        result = workload.measure(root, pool, body, offsets, mixed, reference_counters=counters)
                    if label == 'tidefs':
                        deferred = result['activity'].get('fixed_reads_deferred', 0)
                        assert (0 < deferred <= count) if mixed else deferred == 0, result
                    print(json.dumps(dict(build=label, mixed=mixed, count=count, round=seq,
                                          **result)), flush=True)
        assert not workload.command('zpool', 'list', '-H', '-o', 'name'), 'reference remains imported'


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('runtime', type=Path)
    p.add_argument('--rounds', type=int, default=4)
    args = p.parse_args()
    for name in ('tidefs', 'runtime'):
        setattr(args, name, getattr(args, name).resolve(strict=True))
    main(args)
