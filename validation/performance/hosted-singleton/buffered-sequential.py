#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure exact buffered sequential reads on disposable singleton mounts."""

import argparse
from collections import Counter
import hashlib
import json
from math import ceil
import os
from pathlib import Path
import re
import secrets
import subprocess as sp
import tempfile
import time

from direct_read import command, cpu_ticks, ready, stop

MIB = 1 << 20
SIZE = 64 * MIB


def read_pass(path, expected):
    out = bytearray(SIZE)
    elapsed = []
    fd = os.open(path, os.O_RDONLY)
    before = cpu_ticks()
    wall_start = time.time_ns()
    start = time.monotonic_ns()
    try:
        view = memoryview(out)
        for offset in range(0, SIZE, MIB):
            at = time.monotonic_ns()
            assert os.preadv(fd, [view[offset:offset + MIB]], offset) == MIB
            elapsed.append(time.monotonic_ns() - at)
        duration = time.monotonic_ns() - start
        wall_end = time.time_ns()
        after = cpu_ticks()
        assert os.pread(fd, 1, SIZE) == b''
    finally:
        os.close(fd)
    assert hashlib.sha256(out).hexdigest() == expected
    assert path.stat().st_size == SIZE
    ticks = [a - b for a, b in zip(after, before)]
    return {'MiB_s': 64e9 / duration, 'p95_ms': sorted(elapsed)[ceil(.95 * len(elapsed)) - 1] / 1e6,
            'start_ns': wall_start, 'end_ns': wall_end, 'steal_pct': 100 * ticks[7] / max(1, sum(ticks))}


def trace_passes(trace, runs):
    calls = [Counter() for _ in runs]
    for ln in trace.read_text().splitlines():
        stamp, call = ln.split(maxsplit=2)[1:]
        if 'pread64(' not in call and 'pread64 resumed' not in call:
            continue
        start, micros = stamp.split('.')
        ns = int(start) * 10**9 + int(micros) * 1000
        for run, counts in zip(runs, calls):
            if not run['start_ns'] <= ns < run['end_ns']:
                continue
            match = re.search(r', (\d+), (\d+)\)\s+= (\d+)$', call)
            assert match, f'incomplete or failed member read: {ln}'
            requested, offset, received = map(int, match.groups())
            assert requested == received and received
            counts[(offset, received)] += 1
    for run, counts in zip(runs, calls):
        assert counts
        by_size = Counter()
        for (_, size), repetitions in counts.items():
            by_size[size] += repetitions
        run.pop('MiB_s')
        run.pop('p95_ms')
        run.update(member_calls=sum(counts.values()), member_bytes=sum(s * n for (_, s), n in counts.items()),
                   length_counts=sorted(by_size.items()),
                   repeated_ranges=[(o, s, n) for (o, s), n in counts.most_common(12) if n > 1])


def run(args):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    assert not command('zpool', 'list', '-Ho', 'name')
    assert command('findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE') == 'tmpfs'
    assert not any(Path('/run/tidefs').iterdir())
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    name = 'qaseq' + secrets.token_hex(5)
    with tempfile.TemporaryDirectory(prefix='buffered-seq-', dir=args.scratch) as root:
        root = Path(root)
        disk, mountpoint = root / 'member', root / 'mount'
        mountpoint.mkdir()
        with disk.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 512 * MIB)
        owner, imported = None, False
        zfs = args.arm == 'zfs'
        retained = args.arm == 'retained'
        data = hashlib.shake_256(b'tidefs-buffered-sequential-64MiB').digest(SIZE)
        digest = hashlib.sha256(data).hexdigest()
        path = mountpoint / 'stream'

        def mount(phase, readonly=False):
            argv = [args.cli, 'pool', 'import', name, '--foreground', '--mountpoint', mountpoint,
                    '-o', 'noatime', '--devices', disk]
            config = dict(env)
            if readonly:
                if retained:
                    config['TIDEFS_EXPERIMENT_RETAIN_BUFFERED_MANIFEST'] = '1'
                if args.digest_phases:
                    config['TIDEFS_QA_BUFFERED_DIGEST'] = '1'
                argv += ['--read-only']
                if args.trace:
                    argv = ['strace', '-f', '-qq', '-ttt', '-s', '0', '-e', 'pread64', '-P', disk,
                            '-o', args.trace, *argv]
            logpath = root / (phase + '.log')
            with logpath.open('xb') as log:
                process = sp.Popen(argv, env=config, stdout=log, stderr=sp.STDOUT, start_new_session=True)
            try:
                ready(lambda: os.path.ismount(mountpoint), process)
                ready(lambda: sp.run([args.cli, 'pool', 'status', name], env=env, stdout=sp.DEVNULL,
                                     stderr=sp.DEVNULL, timeout=2).returncode == 0, process)
            except BaseException:
                stop(process)
                print(logpath.read_text(), file=os.sys.stderr)
                raise
            return process

        def export():
            if zfs:
                command('zpool', 'export', name)
            else:
                command(args.cli, 'pool', 'export', name, env=env)
                assert owner.wait(timeout=15) == 0
            assert not os.path.ismount(mountpoint)

        try:
            if zfs:
                command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', mountpoint,
                        '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off', '-O', 'dedup=off',
                        '-O', 'recordsize=128K', '-O', 'sync=standard', name, disk)
                imported = True
                assert str(disk) in command('zpool', 'status', '-P', name)
            else:
                command(args.cli, 'pool', 'create', name, '--no-mount', '--file-devices', '--devices', disk, env=env)
                owner = mount('seed')
            with path.open('xb', buffering=0) as writer:
                assert writer.write(data) == SIZE
                os.fsync(writer.fileno())
            fd = os.open(mountpoint, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            export()
            owner, imported = None, False
            if zfs:
                command('zpool', 'import', '-d', root, '-o', 'cachefile=none', '-o', 'readonly=on', name)
                imported = True
            else:
                owner = mount('reopened', readonly=True)
            assert 'ro' in command('findmnt', '-rn', '-M', mountpoint, '-o', 'OPTIONS').split(',')
            passes = [read_pass(path, digest), read_pass(path, digest)]
            export()
            owner, imported = None, False
            if args.trace:
                trace_passes(args.trace, passes)
            if args.digest_phases:
                with args.digest_phases.open('xb') as out, (root / 'reopened.log').open('rb') as log:
                    out.writelines(row for row in log if row.startswith(b'QA_BUFFERED '))
                for read in passes:
                    read.pop('MiB_s')
                    read.pop('p95_ms')
            print(json.dumps({'arm': args.arm, 'round': args.round, 'trace': bool(args.trace),
                              'sha256': digest, 'size': SIZE, 'passes': passes,
                              'digest_phases': bool(args.digest_phases)}, sort_keys=True))
        finally:
            if imported:
                command('zpool', 'export', name)
            stop(owner)
            if os.path.ismount(mountpoint):
                command('umount', '--no-canonicalize', mountpoint)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('cli', 'scratch'):
        parser.add_argument(key, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('arm', choices=('tide', 'retained', 'zfs'))
    parser.add_argument('round', type=int)
    parser.add_argument('--trace', type=lambda s: Path(s).resolve())
    parser.add_argument('--digest-phases', type=lambda s: Path(s).resolve())
    options = parser.parse_args()
    if options.digest_phases and (options.arm != 'retained' or options.trace or options.digest_phases.exists()):
        parser.error('digest phases need retained metadata, no syscall tracer, and an unused output path')
    if options.trace and (options.arm == 'zfs' or options.trace.exists()):
        parser.error('trace needs an unused output path for the TideFS arm')
    run(options)
