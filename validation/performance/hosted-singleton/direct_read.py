#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Time verified aligned first reads on disposable single-member mounts."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from math import ceil
import mmap
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import tempfile
from threading import Barrier
import time

CHUNK = 128 << 10
ROWS = 16


def command(*argv, env=None):
    p = sp.run(argv, env=env, text=True, capture_output=True, timeout=30)
    if p.returncode:
        raise RuntimeError((argv, p.returncode, p.stdout, p.stderr))
    return p.stdout.strip()


def ready(test, process):
    deadline = time.monotonic() + 10
    while not test():
        assert process.poll() is None and time.monotonic() < deadline, 'mount or service not ready'
        time.sleep(.025)


def stop(process):
    if process and process.poll() is None:
        os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=10)
        except sp.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)


def cpu_ticks():
    with open('/proc/stat') as handle:
        return list(map(int, handle.readline().split()[1:9]))


def direct_counters(pool):
    stats = (Path('/proc/spl/kstat/zfs') / pool / 'iostats').read_text()
    return {row[0]: int(row[2]) for line in stats.splitlines()
            if (row := line.split()) and row[0] in ('direct_read_count', 'direct_read_bytes')}


def timed(rows, clients):
    gate = Barrier(clients + 1)

    def read_batch(batch):
        phases = []
        with mmap.mmap(-1, CHUNK) as buf:
            gate.wait(timeout=10)
            for path, data in batch:
                start = time.monotonic_ns()
                fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
                opened = time.monotonic_ns()
                try:
                    assert os.preadv(fd, [buf], 0) == CHUNK
                    read = time.monotonic_ns()
                    assert buf[:] == data, path
                finally:
                    os.close(fd)
                phases.append((time.monotonic_ns() - start, opened - start, read - opened))
        return phases

    with ThreadPoolExecutor(clients) as pool:
        jobs = [pool.submit(read_batch, rows[i::clients]) for i in range(clients)]
        before = cpu_ticks()
        start = time.monotonic_ns()
        gate.wait(timeout=10)
        samples = [sample for job in jobs for sample in job.result(timeout=30)]
        elapsed = (time.monotonic_ns() - start) / 1e9
        ticks = [a - b for a, b in zip(cpu_ticks(), before)]
    return {'MiB_s': CHUNK * len(rows) / (1 << 20) / elapsed,
            'p95_ms': {key: sorted(point[i] for point in samples)[ceil(.95 * len(samples)) - 1] / 1e6
                       for i, key in enumerate(('file', 'open', 'pread'))},
            'steal_pct': 100 * ticks[7] / max(1, sum(ticks)), 'operations': len(samples)}


def run(args):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(Path('/sys/fs/fuse/connections').iterdir()), 'expected a disposable host'
    assert not command('zpool', 'list', '-Ho', 'name'), 'expected no imported ZFS pools'
    assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
    with tempfile.TemporaryDirectory(prefix='direct-read-', dir=args.scratch) as root:
        root = Path(root)
        member, point, runtime = [root / part for part in ('member', 'mount', 'run')]
        point.mkdir()
        runtime.mkdir(mode=0o700)
        with member.open('xb') as image:
            os.posix_fallocate(image.fileno(), 0, 512 << 20)
        name = 'qadirect' + secrets.token_hex(5)
        rows = [(point / f'entry-{i:02}', hashlib.shake_256(f'direct-read:{i}'.encode()).digest(CHUNK))
                for i in range(ROWS)]
        owner = provider = None
        imported = False
        result = {'mode': args.mode, 'clients': args.clients, 'trace': args.trace is not None}
        with (root / 'mount.log').open('wb') as log:
            def mount(*, hosted=False, readonly=False):
                options = ['--read-only'] if readonly else []
                config = dict(env, TIDEFS_EXPERIMENT_HOST_FILE_READ=str(runtime)) if hosted else env
                process = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                                    point, '-o', 'noatime', *options, '--devices', member],
                                   env=config, stdout=log, stderr=sp.STDOUT, start_new_session=True)
                try:
                    ready(lambda: os.path.ismount(point), process)
                    ready(lambda: sp.run([args.cli, 'pool', 'status', name], env=env, stdout=sp.DEVNULL,
                                         stderr=sp.DEVNULL, timeout=2).returncode == 0, process)
                    return process
                except BaseException:
                    stop(process)
                    raise

            def export_tide():
                command(args.cli, 'pool', 'export', name, env=env)
                assert owner.wait(timeout=15) == 0 and not os.path.ismount(point)

            def export_zfs():
                if os.path.ismount(point):
                    command('umount', '--no-canonicalize', point)
                command('zpool', 'export', name)

            try:
                if args.mode == 'zfs':
                    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
                            '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off', '-O', 'dedup=off',
                            '-O', 'recordsize=128K', '-O', 'sync=standard', name, member)
                    imported = True
                    assert str(member) in command('zpool', 'status', '-P', name)
                    assert Path('/sys/module/zfs/parameters/zfs_dio_enabled').read_text().strip() == '1'
                else:
                    command(args.cli, 'pool', 'create', name, '--no-mount', '--file-devices', '--devices', member, env=env)
                    owner = mount()
                for path, data in rows:
                    with path.open('xb', buffering=0) as writer:
                        assert writer.write(data) == CHUNK
                        os.fsync(writer.fileno())
                fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
                if args.mode == 'zfs':
                    export_zfs()
                    imported = False
                    command('zpool', 'import', '-d', root, '-o', 'cachefile=none', name)
                    imported = True
                else:
                    export_tide()
                    provider_cmd = [args.provider, runtime, '2']
                    if args.trace:
                        assert not args.trace.exists()
                        provider_cmd = ['strace', '-f', '-qq', '-e', 'splice,fcntl', '-o', args.trace, *provider_cmd]
                    provider = sp.Popen(provider_cmd, env=env, stdout=log, stderr=sp.STDOUT, start_new_session=True)
                    ready((runtime / 'manifest-read').is_socket, provider)
                    owner = mount(hosted=args.mode == 'hosted')
                assert os.path.ismount(point)
                before = direct_counters(name) if imported else None
                log.flush()
                start = log.tell()
                result['first_read'] = timed(rows, args.clients)
                if args.phases:
                    log.flush()
                    with (root / 'mount.log').open('rb') as markers:
                        markers.seek(start)
                        phases = [line for line in markers.readlines() if line.startswith(b'QA_DIRECT ')]
                    with args.phases.open('xb') as out:
                        out.writelines(phases)
                if before is not None:
                    result['zfs_dio'] = {field: value - before[field] for field, value in direct_counters(name).items()}
                    assert result['zfs_dio'] == {'direct_read_count': ROWS, 'direct_read_bytes': ROWS * CHUNK}, result
                if args.mode == 'zfs':
                    export_zfs()
                    imported = False
                    command('zpool', 'import', '-d', root, '-o', 'cachefile=none', '-o', 'readonly=on', name)
                    imported = True
                else:
                    export_tide()
                    owner = mount(readonly=True)
                assert 'ro' in command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').split(',')
                for path, data in rows:
                    assert path.read_bytes() == data, path
                result['verified_bytes'] = CHUNK * len(rows)
                result['data_sha256'] = hashlib.sha256(b''.join(data for _, data in rows)).hexdigest()
                if args.mode != 'zfs':
                    export_tide()
            except BaseException:
                print((root / 'mount.log').read_text(), flush=True)
                raise
            finally:
                if imported:
                    export_zfs()
                stop(owner)
                stop(provider)
                if os.path.ismount(point):
                    command('umount', '--no-canonicalize', point)
        if args.trace:
            result['worker_frames'] = args.trace.read_text().count('F_ADD_SEALS')
        print(json.dumps(result), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'provider', 'scratch'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('mode', choices=('native', 'hosted', 'zfs'))
    parser.add_argument('clients', type=int, choices=(1, 2))
    parser.add_argument('--trace', type=lambda s: Path(s).resolve())
    parser.add_argument('--phases', type=lambda s: Path(s).resolve(),
                        help='collect private in-process markers, separately from benchmark runs')
    args = parser.parse_args()
    if args.trace and args.mode == 'zfs':
        parser.error('the trace counts TideFS read-worker completions')
    run(args)
