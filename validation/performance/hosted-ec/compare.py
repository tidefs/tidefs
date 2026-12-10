#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare mounted 2+1 EC with and without the host provider, and RAIDZ1."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from math import ceil
import os
from pathlib import Path
import secrets
import shutil
import subprocess as sp
import tempfile
from threading import Barrier
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
parser.add_argument('provider', type=lambda path: Path(path).resolve(strict=True))
parser.add_argument('zfs_root', type=lambda path: Path(path).resolve(strict=True))
parser.add_argument('mode', choices=('host', 'local', 'zfs'))
parser.add_argument('clients', type=int, choices=(1, 4))
args = parser.parse_args()

RUNTIME = Path('/run/tidefs')
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', RUNTIME, '-o', 'FSTYPE'], text=True).strip() == 'tmpfs'
assert not any(RUNTIME.iterdir())

tide_env = {**os.environ, 'TIDEFS_ROOT_AUTHENTICATION_KEY_HEX': '42' * 32,
            'TIDEFS_CONTENT_CHUNK_SIZE': '65536'}
zfs_env = {**os.environ, 'LD_LIBRARY_PATH': ':'.join(str(args.zfs_root / directory) for directory in
           ('lib/x86_64-linux-gnu', 'usr/lib/x86_64-linux-gnu'))}


def command(*argv, env=None):
    result = sp.run(argv, env=env, text=True, capture_output=True, timeout=30)
    if result.returncode:
        raise RuntimeError((argv, result.returncode, result.stdout, result.stderr))
    return result.stdout.strip()


def zpool(*argv):
    return command(args.zfs_root / 'sbin/zpool', *argv, env=zfs_env)


def zfs(*argv):
    return command(args.zfs_root / 'sbin/zfs', *argv, env=zfs_env)


def export_reference(name, point, *, wait_for_cleanup=False):
    if mounted(point):
        command('umount', '--no-canonicalize', point)
    deadline = time.monotonic() + (5 if wait_for_cleanup else 0)
    while True:
        try:
            zpool('export', name)
            return
        except RuntimeError as error:
            if 'pool is busy' not in str(error) or time.monotonic() >= deadline:
                raise
            time.sleep(.1)


def tide(*argv):
    return command(args.cli, 'pool', *argv, env=tide_env)


def mounted(point):
    return sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=5).returncode == 0


def ready(test, process, seconds=15):
    deadline = time.monotonic() + seconds
    while not test():
        if process.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError('service did not become ready')
        time.sleep(.025)


def directory_sync(point):
    fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def cpu_ticks():
    with open('/proc/stat') as handle:
        return list(map(int, handle.readline().split()[1:9]))


def timed(work, rows, after=lambda: None):
    gate = Barrier(args.clients + 1)

    def run(batch):
        gate.wait(timeout=10)
        latencies = []
        for path, data in batch:
            start = time.monotonic()
            work(path, data)
            latencies.append(time.monotonic() - start)
        return latencies

    with ThreadPoolExecutor(args.clients) as workers:
        futures = [workers.submit(run, rows[index::args.clients]) for index in range(args.clients)]
        before = cpu_ticks()
        start = time.monotonic()
        gate.wait(timeout=10)
        latencies = [elapsed for future in futures for elapsed in future.result(timeout=100)]
        after()
        seconds = time.monotonic() - start
        ticks = [end - start for start, end in zip(before, cpu_ticks())]
    return {'seconds': seconds, 'MiB_s': sum(len(data) for _, data in rows) / (1 << 20) / seconds,
            'p95_ms': sorted(latencies)[ceil(.95 * len(latencies)) - 1] * 1000,
            'steal_pct': 100 * ticks[7] / max(1, sum(ticks)), 'operations': len(latencies)}


def write(path, data):
    with path.open('r+b', buffering=0) as handle:
        assert handle.write(data) == len(data)
        os.fsync(handle.fileno())


def exact(path, expected):
    assert path.read_bytes() == expected, str(path)


root = Path(tempfile.mkdtemp(prefix='qa-ec-foreground-', dir='/var/tmp'))
point = root / 'mount'
point.mkdir()
images = [root / f'member-{n}' for n in range(3)]
for image in images:
    with image.open('xb') as handle:
        os.posix_fallocate(handle.fileno(), 0, 512 << 20)
name = 'qaecforeground' + secrets.token_hex(6)
rows = [(point / f'entry-{n:02}', hashlib.shake_256(f'ec-foreground:{n}'.encode()).digest(128 << 10))
        for n in range(16)]
owner = provider = None
zfs_live = False
try:
    if args.mode == 'zfs':
        assert not zpool('list', '-H', '-o', 'name'), 'expected an empty disposable ZFS host'
        assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
        zpool('create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
              '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off',
              '-O', 'dedup=off', '-O', 'recordsize=64K', '-O', 'sync=standard',
              name, 'raidz1', *images)
        zfs_live = True
        assert all(str(image) in zpool('status', '-P', name) for image in images)
        assert mounted(point)
    else:
        if args.mode == 'host':
            io_dir = RUNTIME / 'foreground-io'
            io_dir.mkdir(mode=0o700)
            provider = sp.Popen([args.provider, io_dir, '2', '2'], env=tide_env)
            ready(lambda: all((io_dir / lane).is_socket() for lane in ('read', 'write')), provider)
        tide('create', name, '--no-mount', '--file-devices', '--redundancy', 'erasure=2+1', '--devices', *images)

        def mount_tide(*flags):
            with (root / 'owner.log').open('ab') as log:
                child = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                                  point, '--options', 'noatime', *flags, '--devices', *images],
                                 env=tide_env, stdout=log, stderr=log)
            return child

        owner = mount_tide()
        ready(lambda: mounted(point), owner)
        mount_options = command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').split(',')
        assert 'noatime' in mount_options and 'rw' in mount_options, mount_options

    # Precreate an empty, durable predecessor for each file. Both sides
    # therefore time only ordinary writes and durability, not creation.
    for path, _ in rows:
        path.touch(exist_ok=False)
    directory_sync(point)
    result = {'mode': args.mode, 'clients': args.clients,
              'durable_write': timed(write, rows, lambda: directory_sync(point))}
    if args.mode == 'zfs':
        export_reference(name, point)
        zfs_live = False
        zpool('import', '-d', root, '-o', 'cachefile=none', '-o', 'readonly=on', name)
        zfs_live = True
        assert zfs('get', '-H', '-o', 'value', 'mounted', name) == 'yes'
    else:
        tide('export', name)
        assert owner.wait(timeout=20) == 0
        owner = mount_tide('--read-only')
        ready(lambda: mounted(point), owner)
    assert 'ro' in command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').split(',')
    result['first_read'] = timed(exact, rows)
    result['warm_read'] = timed(exact, rows)
    result['verified_bytes_per_pass'] = sum(len(data) for _, data in rows)
    result['payload_sha256'] = hashlib.sha256(b''.join(data for _, data in rows)).hexdigest()
    if args.mode != 'zfs':
        tide('export', name)
        assert owner.wait(timeout=20) == 0
except BaseException:
    log = root / 'owner.log'
    if log.exists():
        print(log.read_text(), flush=True)
    raise
finally:
    if zfs_live:
        export_reference(name, point, wait_for_cleanup=True)
    if owner is not None and owner.poll() is None:
        owner.kill()
        owner.wait(timeout=10)
    if mounted(point):
        command('umount', '--lazy', '--no-canonicalize', point)
    if provider is not None and provider.poll() is None:
        provider.terminate()
        provider.wait(timeout=10)
    shutil.rmtree(root)

print(json.dumps(result), flush=True)
