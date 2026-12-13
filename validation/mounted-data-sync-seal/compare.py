#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare writable-mounted singleton filesystems after clean read-only reimport."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from math import ceil
import os
from pathlib import Path
import secrets
import shutil
import struct
import subprocess as sp
import tempfile
from threading import Barrier
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
parser.add_argument('provider', type=lambda path: Path(path).resolve(strict=True))
parser.add_argument('zfs_root', type=lambda path: Path(path).resolve(strict=True))
parser.add_argument('mode', choices=('selector', 'detached', 'buffered', 'append', 'native', 'zfs'))
parser.add_argument('clients', type=int, choices=(1, 4))
parser.add_argument('--body-only-admission', action='store_true', help='do not reuse the Store dependency barrier as body admission')
parser.add_argument('--routing', action='store_true', help='record routing separately from timing rows')
parser.add_argument('--phase-trace', type=lambda path: Path(path).resolve(),
                    help='write FUSE and raw-member boundary records to a new directory')
parser.add_argument('--sync-stacks', action='store_true', help='include member sync call sites in the phase trace')
parser.add_argument('--clean-flush', action='store_true', help='enable the private clean FLUSH candidate')
parser.add_argument('--files', type=int, choices=(16, 64), default=64)
args = parser.parse_args()

if args.body_only_admission and args.mode != 'append':
    parser.error('--body-only-admission requires append mode')

if args.phase_trace and args.mode == 'zfs':
    parser.error('--phase-trace is for the TideFS roles')

if args.sync_stacks and not args.phase_trace:
    parser.error('--sync-stacks requires --phase-trace')
if args.clean_flush and args.mode not in ('detached', 'selector'):
    parser.error('--clean-flush requires detached mounted admission')

RUNTIME = Path('/run/tidefs')
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', RUNTIME, '-o', 'FSTYPE'], text=True).strip() == 'tmpfs'
assert not any(RUNTIME.iterdir())

tide_env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
tide_env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE='65536')
# Both TideFS roles share the same provider and mount options. Only
# the candidate enables the singleton detached body route and its
# existing barrier admission handoff.
for flag in ('TIDEFS_TEST_DETACHED_FILE_WRITES', 'TIDEFS_TEST_DEFER_FILE_BARRIERS'):
    tide_env.pop(flag, None)
    if args.mode in ('selector', 'detached'):
        tide_env[flag] = '1'
tide_env.pop('TIDEFS_TEST_CLEAN_FILE_FLUSH', None)
tide_env.pop('TIDEFS_QA_SYNC_STACKS', None)
if args.clean_flush:
    tide_env['TIDEFS_TEST_CLEAN_FILE_FLUSH'] = '1'
tide_env.pop('TIDEFS_TEST_DEFER_SELECTOR', None)
tide_env.pop('TIDEFS_FUSE_OP_DIAGNOSTICS', None)
if args.mode == 'selector':
    tide_env['TIDEFS_TEST_DEFER_SELECTOR'] = '1'
if args.routing:
    tide_env['TIDEFS_FUSE_OP_DIAGNOSTICS'] = '1'
    if args.mode == 'append':
        tide_env['TIDEFS_QA_APPEND_CENSUS'] = '1'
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
            phases = work(path, data)
            latencies.append((time.monotonic() - start, phases))
        return latencies

    with ThreadPoolExecutor(args.clients) as workers:
        futures = [workers.submit(run, rows[index::args.clients]) for index in range(args.clients)]
        before = cpu_ticks()
        start = time.monotonic()
        gate.wait(timeout=10)
        latencies = [elapsed for future in futures for elapsed in future.result(timeout=100)]
        before_drain = time.monotonic()
        after()
        seconds = time.monotonic() - start
        drain_ms = (start + seconds - before_drain) * 1000
        ticks = [end - start for start, end in zip(before, cpu_ticks())]
    def p95(values):
        return sorted(values)[ceil(.95 * len(values)) - 1] * 1000

    result = {'seconds': seconds, 'MiB_s': sum(len(data) for _, data in rows) / (1 << 20) / seconds,
              'p95_ms': p95([wall for wall, _ in latencies]),
              'steal_pct': 100 * ticks[7] / max(1, sum(ticks)), 'operations': len(latencies)}
    if latencies[0][1] is not None:
        result['stage_p95_ms'] = dict(zip(('open', 'write', 'fsync', 'close'),
                                          [p95([(stop - start) / 1e9 for start, stop in column])
                                           for column in zip(*(sample[1] for _, sample in latencies))]))
        result['directory_sync_ms'] = drain_ms
        if args.phase_trace:
            with (args.phase_trace / 'app.json').open('x') as out:
                json.dump({'window': [round(start * 1e9), round(before_drain * 1e9)],
                           'files': [{'inode': path.stat().st_ino, 'name': path.name,
                                      'stages': stages} for _, (path, stages) in latencies]}, out)
    return result


def write(path, data):
    start = time.monotonic_ns()
    stage = 'open'
    try:
        with path.open('r+b', buffering=0) as handle:
            opened = time.monotonic_ns()
            stage = 'write'
            assert handle.write(data) == len(data)
            written = time.monotonic_ns()
            stage = 'fsync'
            os.fdatasync(handle.fileno())
            synced = time.monotonic_ns()
            stage = 'close'
        return path, [(start, opened), (opened, written), (written, synced), (synced, time.monotonic_ns())]
    except OSError as err:
        print(json.dumps({'mode': args.mode, 'clients': args.clients, 'failed_stage': stage,
                          'errno': err.errno, 'file': path.name}), flush=True)
        raise


def exact(path, expected):
    assert path.read_bytes() == expected, str(path)


root = Path(tempfile.mkdtemp(prefix='qa-singleton-foreground-', dir=os.environ["QA_SCRATCH"]))
point = root / 'mount'
point.mkdir()
images = [root / f'member-{n}' for n in range(1)]
for image in images:
    with image.open('xb') as handle:
        os.posix_fallocate(handle.fileno(), 0, 512 << 20)
name = 'qasingleforeground' + secrets.token_hex(6)
rows = [(point / f'entry-{n:02}', hashlib.shake_256(f'singleton-foreground:{n}'.encode()).digest(64 << 10))
        for n in range(args.files)]
owner = provider = None
shim = root / 'trace.so'


def trace_env(role):
    if not args.phase_trace:
        return tide_env
    env = {**tide_env, 'LD_PRELOAD': str(shim), 'TIDEFS_QA_MEMBER': str(images[0]),
           'TIDEFS_QA_TRACE': str(args.phase_trace / f'{role}.bin')}
    if args.sync_stacks:
        env['TIDEFS_QA_SYNC_STACKS'] = str(args.phase_trace / f'{role}.stacks')
    return env


zfs_live = False
try:
    if args.phase_trace:
        args.phase_trace.mkdir(mode=0o700)
        command('cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
                '-o', shim, Path(__file__).with_name('trace.c'), '-ldl')
    if args.mode == 'zfs':
        assert not zpool('list', '-H', '-o', 'name'), 'expected an empty disposable ZFS host'
        assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
        zpool('create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
              '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off',
              '-O', 'dedup=off', '-O', 'recordsize=64K', '-O', 'sync=standard',
              name, *images)
        zfs_live = True
        assert all(str(image) in zpool('status', '-P', name) for image in images)
        assert mounted(point)
    else:
        io_dir = RUNTIME / 'foreground-io'
        io_dir.mkdir(mode=0o700)
        if args.mode == 'append':
            tide_env.update(TIDEFS_QA_FUSE_BODY_PROVIDER=str(io_dir), TIDEFS_QA_DETACHED_CHUNK_POOL=name,
                            TIDEFS_QA_UNMARKED_APPEND='1')
            if args.body_only_admission:
                tide_env['TIDEFS_QA_BODY_ONLY_ADMISSION'] = '1'
        if args.mode != 'native':
            provider = sp.Popen([args.provider, io_dir, '2', '2'], env=trace_env('provider'))
            ready(lambda: all((io_dir / lane).is_socket() for lane in ('read', 'write')), provider)
        tide('create', name, '--no-mount', '--file-devices', '--devices', *images)

        def mount_tide(*flags):
            with (root / 'owner.log').open('ab') as log:
                verb = ['import', name, '--foreground', '--mountpoint', point] if args.mode in ('append', 'native') else ['mount', name, point]
                child = sp.Popen([args.cli, 'pool', *verb, '--options', 'noatime', *flags, '--devices', *images],
                                 env=tide_env if flags else trace_env('owner'), stdout=log, stderr=log)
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
    if args.mode in ('append', 'native', 'zfs'):
        warm = point / 'warm'
        warm.touch(exist_ok=False)
        write(warm, b'prime the generation credit')
        directory_sync(point)
    log = root / 'owner.log'
    log_start = log.stat().st_size if args.routing and log.exists() else 0
    result = {'mode': args.mode, 'clients': args.clients, 'routing': args.routing, 'clean_flush': args.clean_flush,
              'body_only_admission': args.body_only_admission,
              'durable_write': timed(write, rows, lambda: directory_sync(point))}
    if args.mode != 'zfs' and args.routing:
        with log.open('rb') as handle:
            handle.seek(log_start)
            trace = handle.read()
        if args.phase_trace:
            (args.phase_trace / 'routing.log').write_bytes(trace)
        result['routing_counts'] = {
            name: trace.count(marker) for name, marker in {
                'write_ingress': b'fuse write start',
                'selector_pending': b'exact selector parked',
                'barrier_wait': b'fuse file barrier parked',
                'body_stable_while_selector_pending': b'body stable before selector completion',
            }.items()
        }
        if 'TIDEFS_TEST_DEFER_SELECTOR' not in tide_env:
            assert result['routing_counts']['selector_pending'] == 0
    if args.routing and args.mode == 'append':
        prefix = b'tidefs-append-route: '
        result['admission_census'] = dict(Counter(line[len(prefix):].decode() for line in trace.splitlines()
                                                  if line.startswith(prefix)))
    if args.phase_trace and args.mode in ('append', 'native'):
        event = struct.Struct('<6Qq2I')
        window = json.loads((args.phase_trace / 'app.json').read_text())['window']
        def census(role):
            data = (args.phase_trace / f'{role}.bin').read_bytes()
            rows = [r for r in event.iter_unpack(data) if r[0] >= window[0] and r[1] <= window[1]]
            return {'prefix_writes': sum(r[5:8] == (66393, 66393, 4) for r in rows),
                    'all_member_pwrite': sum(r[7] == 4 for r in rows),
                    'member_fsync': sum(r[7] == 5 for r in rows),
                    'member_fdatasync': sum(r[7] == 6 for r in rows),
                    'member_sync_ms': sum(r[1]-r[0] for r in rows if r[7] in (5,6)) / 1e6}
        result['member_census'] = {role: census(role) for role in ('owner', 'provider') if (args.phase_trace / f'{role}.bin').exists()}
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
    if args.mode in ('append', 'native', 'zfs'):
        exact(point / 'warm', b'prime the generation credit')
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
