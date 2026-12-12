#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the shared authenticated unit carrier on a disposable FUSE mount."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import secrets
import signal
import statistics
import struct
import subprocess as sp
import tempfile
import time

from direct_read import command, ready, sealed_frames, stop

UNIT = 128 << 10
MIB = 1 << 20
FILES = 8


def routes(path):
    text = path.read_text()
    magics = [bytes.fromhex(value.replace(r'\x', '')) for value in re.findall(r'iov_base="((?:\\x[0-9a-f]{2}){4})', text)]
    return Counter(m.decode() for m in magics if m.startswith(b'TW')), sealed_frames(text)


def fuse_status(trace, node, count, filepath):
    status = {}
    target = set()
    for line in trace.read_text().splitlines():
        if ' read(' in line or 'read resumed>' in line:
            match = re.search(r', "((?:\\x[0-9a-f]{2})+)"', line)
            if not match:
                continue
            data = bytes.fromhex(match[1].replace(r'\x', ''))
            if len(data) >= 60 and struct.unpack_from('<I', data, 4)[0] == 15:
                unique, ino = struct.unpack_from('<QQ', data, 8)
                off, size = struct.unpack_from('<QI', data, 48)
                if ino == node and off == 0 and size == count:
                    target.add(unique)
        elif ' writev(' in line:
            match = re.search(r'iov_base="((?:\\x[0-9a-f]{2}){16})"', line)
            if match:
                length, error, unique = struct.unpack('<IiQ', bytes.fromhex(match[1].replace(r'\x', '')))
                status[unique] = (length, error)
    observed = [status.get(unique) for unique in sorted(target)]
    assert observed == [(16, -errno.EIO)], (filepath, observed, sorted(target))
    return observed


def run(args):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not list(Path('/sys/fs/fuse/connections').iterdir()) and not command('zpool', 'list', '-Ho', 'name')
    assert command('findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE') == 'tmpfs'
    assert not any(Path('/run/tidefs').iterdir())
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32, TIDEFS_CONTENT_CHUNK_SIZE=str(MIB),
               TIDEFS_EXPERIMENT_CONTENT_UNITS='1')
    name = 'qawindow' + secrets.token_hex(4)
    width = args.kib * 1024
    zfs = args.arm == 'zfs'
    baseline = args.arm == 'shipped'
    if zfs or baseline:
        env.pop('TIDEFS_EXPERIMENT_CONTENT_UNITS')
        env.pop('TIDEFS_CONTENT_CHUNK_SIZE')
    with tempfile.TemporaryDirectory(prefix='unit-window-', dir=args.scratch) as root:
        root = Path(root)
        point, member, lane = (root / part for part in ('mount', 'member', 'lane'))
        point.mkdir()
        lane.mkdir(mode=0o700)
        with member.open('xb') as f:
            f.truncate(128 * MIB)
        files = {point / f'entry-{i}': hashlib.shake_256(f'unit-window-{i}'.encode()).digest(MIB)
                 for i in range(FILES)}
        owner = provider = None
        bdi = current = None

        def mount(phase, options=(), hosted=False):
            config = dict(env)
            if hosted:
                config.update(TIDEFS_EXPERIMENT_HOST_FILE_READ=str(lane), TIDEFS_EXPERIMENT_HOST_READ_WIDTH='2',
                              TIDEFS_EXPERIMENT_HOST_REQUEST_VIEWS='1', TIDEFS_EXPERIMENT_HOST_MAP_UNITS='1',
                              TIDEFS_EXPERIMENT_HOST_BUFFERED_UNITS='1', TIDEFS_EXPERIMENT_HOST_RECLAIM_JOIN='1')
            logpath = root / phase
            with logpath.open('xb') as log:
                argv = [args.cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                        '-o', 'noatime', '--devices', member, *options]
                if phase == 'active' and args.fault_trace:
                    argv = ['strace', '-f', '-qq', '-xx', '-yy', '-s', '96', '-e', 'read,writev',
                            '-P', '/dev/fuse', '-o', args.fault_trace, *argv]
                p = sp.Popen(argv, env=config,
                             stdout=log, stderr=sp.STDOUT, start_new_session=True)
            try:
                ready(lambda: os.path.ismount(point), p)
                ready(lambda: sp.run([args.cli, 'pool', 'status', name], env=env, stdout=sp.DEVNULL,
                                     stderr=sp.DEVNULL, timeout=2).returncode == 0, p)
            except BaseException:
                stop(p)
                print(logpath.read_text(), flush=True)
                raise
            return p

        def export():
            nonlocal bdi
            if bdi:
                bdi.write_text(f'{current}\n')
                bdi = None
            if zfs:
                command('zpool', 'export', name)
            else:
                command(args.cli, 'pool', 'export', name, env=env)
                assert owner.wait(timeout=15) == 0
            assert not os.path.ismount(point)

        def probe(path, offset):
            fd = os.open(path, os.O_RDONLY)
            try:
                data = os.pread(fd, width, offset)
            finally:
                os.close(fd)
            assert data == files[path][offset:offset + width], (path, offset, len(data))

        try:
            if zfs:
                command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
                        '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off', '-O', 'dedup=off',
                        '-O', 'recordsize=128K', '-O', 'sync=standard', name, member)
            else:
                command(args.cli, 'pool', 'create', name, '--no-mount', '--file-devices', '--devices', member, env=env)
                owner = mount('seed')
            for path, data in files.items():
                with path.open('xb', buffering=0) as writer:
                    assert writer.write(data) == MIB
                    os.fsync(writer.fileno())
            fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
            export()
            owner = None
            if args.arm == 'host':
                argv = [args.worker, lane, '2']
                if args.trace:
                    argv = ['strace', '-f', '-qq', '-xx', '-yy', '-e', 'recvmsg,splice,fcntl', '-o', args.trace, *argv]
                with (root / 'worker.log').open('wb') as log:
                    provider = sp.Popen(argv, env=env, stdout=log, stderr=sp.STDOUT, start_new_session=True)
                ready((lane / 'manifest-read').is_socket, provider)
            if zfs:
                command('zpool', 'import', '-d', root, '-o', 'cachefile=none', '-o', 'readonly=on', name)
                assert str(member) in command('zpool', 'status', '-P', name)
                assert 'ro' in command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').split(',')
            else:
                owner = mount('active', ('--read-only',) if baseline else (), hosted=args.arm == 'host')
                dev = point.stat().st_dev
                knob = Path(f'/sys/class/bdi/{os.major(dev)}:{os.minor(dev)}/read_ahead_kb')
                current = int(knob.read_text())
                assert current == 128
                if args.kib != current:
                    knob.write_text(f'{args.kib}\n')
                    assert int(knob.read_text()) == args.kib
                    bdi = knob
            if args.fault:
                paths = list(files)
                needle = files[paths[0]][5 * UNIT:5 * UNIT + 32]
                with member.open('r+b', buffering=0) as disk:
                    with mmap.mmap(disk.fileno(), 0, access=mmap.ACCESS_READ) as media:
                        at = media.find(needle)
                        assert at >= 0 and media.find(needle, at + 1) < 0
                    original = os.pread(disk.fileno(), 1, at)
                    assert os.pwrite(disk.fileno(), bytes([original[0] ^ 1]), at) == 1
                    os.fsync(disk.fileno())
                    try:
                        probe(paths[0], 0)
                        try:
                            probe(paths[0], MIB - width if width > UNIT else 5 * UNIT)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        else:
                            raise AssertionError('damaged selected unit returned data')
                        scrub = sp.run([args.cli, 'pool', 'scrub', name, '--json'], env=env,
                                       capture_output=True, text=True, timeout=30)
                        report = json.loads(scrub.stdout)
                        assert scrub.returncode == 1 and not report['pass'] and report['blocks_unreadable'] == 1
                        assert report['findings'][0]['block_id']['inode_id'] == paths[0].stat().st_ino
                        print('scrub detected the unrequested damaged unit', flush=True)
                    finally:
                        assert os.pwrite(disk.fileno(), original, at) == 1
                        os.fsync(disk.fileno())
                probe(paths[1], MIB - width)
                lost_inode = paths[2].stat().st_ino
                provider.send_signal(signal.SIGSTOP)
                os.waitpid(provider.pid, os.WUNTRACED)
                try:
                    with ThreadPoolExecutor(max_workers=1) as pool:
                        pending = pool.submit(probe, paths[2], 0)
                        time.sleep(.15)
                        assert not pending.done(), 'read did not wait for the stopped provider'
                        provider.kill()
                        provider.wait(timeout=2)
                        try:
                            pending.result(timeout=4)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                        else:
                            print('kernel delivered exact bytes after provider loss; checking original FUSE status', flush=True)
                finally:
                    if provider.poll() is None:
                        provider.send_signal(signal.SIGCONT)
                print('selected corruption returned EIO', flush=True)
            else:
                spans = []
                start = time.monotonic_ns()
                for path, data in files.items():
                    fd = os.open(path, os.O_RDONLY)
                    try:
                        at = time.monotonic_ns()
                        got = os.pread(fd, MIB, 0)
                        spans.append(time.monotonic_ns() - at)
                    finally:
                        os.close(fd)
                    assert got == data, (path, len(got))
                elapsed = time.monotonic_ns() - start
                if not args.trace:
                    print(f'{args.arm} {args.kib} {FILES * 1e9 / elapsed:.3f} '
                          f'{statistics.quantiles(spans, n=20, method="inclusive")[-1] / 1e6:.3f}', flush=True)
            export()
            owner = None
            stop(provider)
            if args.fault_trace:
                print(f'provider-loss original FUSE status: {fuse_status(args.fault_trace, lost_inode, width, paths[2])}', flush=True)
            if args.trace:
                expected = Counter({f'TW{i}{width // UNIT}': FILES for i in range(0, 8, width // UNIT)})
                observed, seals = routes(args.trace)
                print(f'route {args.kib}: {dict(observed)}, {seals} seals', flush=True)
                if args.fault:
                    assert seals >= 3 and observed[f'TW0{width // UNIT}'] >= 1
                else:
                    assert observed == expected and seals == sum(expected.values()), (observed, expected, seals)
            if zfs:
                command('zpool', 'import', '-d', root, '-o', 'cachefile=none', '-o', 'readonly=on', name)
            else:
                owner = mount('reopened', ('--read-only',))
            for path, data in files.items():
                assert path.read_bytes() == data
            export()
            owner = None
            print(f'exact reopen {args.arm} {args.kib}', flush=True)
        except BaseException:
            for log in ('seed', 'active', 'worker.log', 'reopened'):
                if (root / log).exists():
                    print(f'{log}: {(root / log).read_text()[-4000:]}', flush=True)
            raise
        finally:
            if bdi and bdi.exists():
                bdi.write_text(f'{current}\n')
            stop(provider)
            stop(owner)
            if os.path.ismount(point):
                if zfs:
                    command('zpool', 'export', name)
                else:
                    command('umount', '--no-canonicalize', point)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('cli', 'worker', 'scratch'):
        parser.add_argument(key, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('arm', choices=('host', 'native', 'shipped', 'zfs'))
    parser.add_argument('kib', type=int, choices=(128, 512))
    parser.add_argument('--trace', type=lambda s: Path(s).resolve())
    parser.add_argument('--fault', action='store_true')
    parser.add_argument('--fault-trace', type=lambda s: Path(s).resolve())
    args = parser.parse_args()
    if (args.trace or args.fault) and args.arm != 'host' or args.fault and args.trace:
        parser.error('trace and worker-loss trials must run separately on the hosted arm')
    if args.fault != bool(args.fault_trace):
        parser.error('fault tests require a wire trace')
    run(args)
