#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a bounded fresh-write and buffered-read workload on disposable media."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from math import ceil
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
from threading import Barrier
import time

from direct_read import CHUNK, command, cpu_ticks, ready, stop


def sync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def timed(rows, clients, operation, drain=lambda: None):
    gate = Barrier(clients + 1)

    def run(batch):
        samples = []
        gate.wait(5)
        for path, data in batch:
            start = time.monotonic_ns()
            stages = operation(path, data)
            samples.append((time.monotonic_ns() - start, *stages))
        return samples

    with ThreadPoolExecutor(clients) as pool:
        workers = [pool.submit(run, rows[i::clients]) for i in range(clients)]
        prior = cpu_ticks()
        start = time.monotonic_ns()
        gate.wait(5)
        samples = [sample for worker in workers for sample in worker.result(timeout=45)]
        drain_start = time.monotonic_ns()
        drain()
        seconds = (time.monotonic_ns() - start) / 1e9
        ticks = [a - b for a, b in zip(cpu_ticks(), prior)]
    return dict(seconds=seconds, mib_s=sum(len(data) for _, data in rows) / (1 << 20) / seconds,
                p95_ms=[sorted(column)[ceil(len(rows) * .95) - 1] / 1e6 for column in zip(*samples)],
                drain_ms=(start + seconds * 1e9 - drain_start) / 1e6,
                steal_pct=100 * ticks[7] / max(1, sum(ticks)))


def write(path, data):
    with path.open('r+b', buffering=0) as f:
        before = time.monotonic_ns()
        assert f.write(data) == len(data), path
        written = time.monotonic_ns()
        os.fsync(f.fileno())
        return written - before, time.monotonic_ns() - written


def read(path, data):
    with path.open('rb', buffering=0) as f:
        assert os.pread(f.fileno(), len(data), 0) == data, path
        assert os.pread(f.fileno(), 1, len(data)) == b'', path
    return ()


def trace_window(directory, member, lower, upper):
    """Count exact member operations started inside the application phase."""
    from collections import Counter
    import re

    counts = Counter()
    pattern = re.compile(r'^(\d+\.\d+) (\w+)\((.*)\)\s+= (\d+)')
    for path in directory.glob('*.trace.*'):
        role = path.name.split('.')[0]
        for line in path.read_text().splitlines():
            match = pattern.match(line)
            if not match:
                continue
            stamp, call, arguments, result = match.groups()
            if not lower <= float(stamp) < upper or f'<{member}>' not in arguments:
                continue
            if call in ('fsync', 'fdatasync') and result == '0':
                counts[f'{role}.{call}'] += 1
            elif call == 'pwrite64' and arguments.rsplit(', ', 1)[-1] in ('282624', '286720'):
                counts[f'{role}.selector_write'] += 1
            elif call == 'splice' and int(result) > 0:
                counts[f'{role}.member_splice'] += 1
                counts[f'{role}.member_splice_bytes'] += int(result)
    return dict(counts)


def scenario(args):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert command('findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE') == 'tmpfs'
    assert not list(Path('/sys/fs/fuse/connections').iterdir()) and not command('zpool', 'list', '-Ho', 'name')
    assert not (args.trace and args.arm == 'zfs'), 'trace covers TideFS processes, not the ZFS kernel'
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_CONTENT_CHUNK_SIZE=str(CHUNK), TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='14' * 32)
    with tempfile.TemporaryDirectory(prefix='qa-detached-', dir=args.scratch) as work:
        root = Path(work)
        point, member, runtime = (root / part for part in ('mount', 'member', 'io'))
        point.mkdir()
        runtime.mkdir(mode=0o700)
        with member.open('xb') as f:
            f.truncate(128 << 20)
            if args.preallocate:
                os.posix_fallocate(f.fileno(), 0, 128 << 20)
                os.fsync(f.fileno())
        name = 'qadetbench' + secrets.token_hex(4)
        rows = [(point / str(i), hashlib.shake_256(f'detached/{i}'.encode()).digest(args.bytes))
                for i in range(args.files)]
        owner = None
        services = []
        result = dict(arm=args.arm, clients=args.clients, files=args.files, bytes_per_file=args.bytes)

        windows = {}
        def launch(role, argv, log):
            if args.trace:
                argv = ['strace', '-ff', '-ttt', '-yy', '-s', '0', '-e',
                        'trace=fdatasync,fsync,pwrite64,splice',
                        '-o', root / f'{role}.trace', *argv]
            return sp.Popen(argv, env=env, stdout=log, stderr=sp.STDOUT, start_new_session=True)

        def phase(name, operation, drain=lambda: None):
            start = time.time()
            result[name] = timed(rows, args.clients, operation, drain)
            windows[name] = (start, time.time())

        def ctl(*argv):
            return command(args.cli, *argv, env=env)

        def export():
            nonlocal owner
            if args.arm == 'zfs':
                command('zpool', 'export', name)
            else:
                ctl('pool', 'export', name)
                assert owner.wait(timeout=12) == 0
                owner = None
            assert not os.path.ismount(point)

        def mount(log, *, create=False, readonly=False):
            nonlocal owner
            if args.arm == 'zfs':
                if create:
                    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
                            '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off', '-O', 'dedup=off',
                            '-O', 'recordsize=128K', '-O', 'sync=standard', name, member)
                    assert str(member) in command('zpool', 'status', '-P', name)
                else:
                    options = ['-o', 'readonly=on'] if readonly else []
                    command('zpool', 'import', '-d', root, '-o', 'cachefile=none', *options, name)
            else:
                opts = ['--read-only'] if readonly else []
                role = 'write_owner' if create else 'read_owner' if not readonly else 'verify_owner'
                owner = launch(role, [args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                                      point, '-o', 'noatime', *opts, '--devices', member], log)
                ready(lambda: os.path.ismount(point), owner)
                ready(lambda: sp.run([args.cli, 'pool', 'status', name], env=env, stdout=sp.DEVNULL,
                                     stderr=sp.DEVNULL, timeout=2).returncode == 0, owner)
            options = command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').split(',')
            assert ('ro' if readonly else 'rw') in options, options

        try:
            with (root / 'mount.log').open('wb') as log:
                if args.arm != 'zfs':
                    ctl('pool', 'create', name, '--no-mount', '--file-devices', '--devices', member)
                if args.arm != 'native':
                    if args.arm != 'zfs':
                        env['TIDEFS_QA_DETACHED_FILE_ROOT'] = '1'
                    if args.arm == 'hosted':
                        providers = [('writer', args.writer, 'append-write')]
                        if not args.write_only:
                            providers.append(('reader', args.reader, 'manifest-read'))
                        for role, executable, socket in providers:
                            service = launch(role, [executable, runtime, str(args.clients)], log)
                            services.append(service)
                            ready((runtime / socket).is_socket, service)
                        env.update(TIDEFS_EXPERIMENT_HOST_APPEND_WRITE=str(runtime),
                                   TIDEFS_QA_DETACHED_WRITE_INGRESS='1')
                        if not args.write_only:
                            env['TIDEFS_EXPERIMENT_HOST_FILE_READ'] = str(runtime)
                mount(log, create=True)
                for path, _ in rows:
                    path.touch(exist_ok=False)
                sync_directory(point)
                phase('write', write, lambda: sync_directory(point))
                export()
                if args.arm != 'zfs' and args.arm != 'native':
                    # Confirm every workload body actually used detached geometry.
                    from mmap import mmap, ACCESS_READ
                    with member.open('rb') as f, mmap(f.fileno(), 0, access=ACCESS_READ) as media:
                        for _, data in rows:
                            at = media.find(data)
                            assert at > 140 and media[at-140:at-132] == b'VLOSREC1'
                            assert media[at-44:at-36] == b'VFSCHNK1' and media[at-52:at-44] == bytes(8)
                if not args.write_only:
                    mount(log)
                    phase('first_read', read)
                    phase('repeat_read', read)
                    export()
                mount(log, readonly=True)
                for path, data in rows:
                    read(path, data)
                result['digest'] = hashlib.sha256(b''.join(data for _, data in rows)).hexdigest()
                export()
        except BaseException:
            print((root / 'mount.log').read_text(errors='replace'), flush=True)
            raise
        finally:
            if args.arm == 'zfs' and name in command('zpool', 'list', '-Ho', 'name').splitlines():
                command('zpool', 'export', name)
            stop(owner)
            for service in services:
                stop(service)
            if os.path.ismount(point):
                command('umount', '--lazy', '--no-canonicalize', point)
        if args.trace:
            result['trace'] = {name: trace_window(root, member, *window) for name, window in windows.items()}
            if args.arm == 'hosted':
                # One physical record: 96-byte header, 44-byte content
                # header, file payload, 16-byte footer, 112-byte trailer.
                frame = args.bytes + 268
                assert result['trace']['write'].get('writer.member_splice_bytes') == len(rows) * frame, result['trace']
                if not args.write_only:
                    read_bytes = result['trace']['first_read'].get('reader.member_splice_bytes', 0)
                    assert 0 < read_bytes <= len(rows) * frame and read_bytes % frame == 0, result['trace']
        assert not list(Path('/sys/fs/fuse/connections').iterdir()) and not command('zpool', 'list', '-Ho', 'name')
    print(json.dumps(result), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'writer', 'reader', 'scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('arm', choices=('native', 'detached', 'hosted', 'zfs'))
    parser.add_argument('clients', type=int, choices=(1, 2))
    parser.add_argument('--trace', action='store_true', help='diagnostic member syscall counts; do not time against OpenZFS')
    parser.add_argument('--files', type=int, choices=(4, 16), default=16)
    parser.add_argument('--bytes', type=int, choices=(4096, 65536, CHUNK), default=CHUNK)
    parser.add_argument('--write-only', action='store_true', help='skip timed reads; still verify on a read-only reopen')
    parser.add_argument('--preallocate', action='store_true', help='reserve the entire member on the backing filesystem')
    args = parser.parse_args()
    if args.bytes != CHUNK and not args.write_only:
        parser.error('short payloads require --write-only; the hosted read case uses full chunks')
    scenario(args)
