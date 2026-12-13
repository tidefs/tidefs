#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare a trusted archive on fresh members in a disposable Linux guest."""

import argparse
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import sys
import tempfile
import time

CHECK = Path(__file__).resolve().parents[2] / 'scripts/tidefs-source-tree-check.py'
ORDERS = (
    ('stock', 'zfs', 'inline', 'hosted'),
    ('hosted', 'inline', 'zfs', 'stock'),
    ('inline', 'stock', 'hosted', 'zfs'),
)


def command(*argv, env=None, timeout=60):
    return sp.check_output(argv, env=env, text=True, timeout=timeout, stdin=sp.DEVNULL).strip()


def wait_for(predicate, child):
    deadline = time.monotonic() + 30
    while child.poll() is None and time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(0.03)
    raise RuntimeError(f'child failed readiness: {child.args}, exit={child.poll()}')


def cpu():
    fields = [int(x) for x in Path('/proc/stat').read_text().splitlines()[0].split()[1:9]]
    return sum(fields), fields[7]


def compare(args, arm, pair, cut=False):
    name = 'qatar' + secrets.token_hex(6)
    with tempfile.TemporaryDirectory(prefix=name + '-', dir=args.scratch) as temporary:
        root = Path(temporary)
        point = root / 'mount'
        point.mkdir()
        image = root / 'member'
        with image.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, args.member_mib << 20)
            os.fsync(f.fileno())
        if image.stat().st_blocks * 512 < image.stat().st_size:
            raise RuntimeError('member was not preallocated')
        env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32,
                   TIDEFS_CONTENT_CHUNK_SIZE=str(128 << 10))
        loop = arm == 'stock-loop'
        cli = args.stock if arm in ('stock', 'stock-loop') else args.candidate
        member = image
        owner = writer = None
        zfs_created = False
        zfs = arm == 'zfs'

        def ctl(*argv):
            return command(cli, 'pool', *argv, env=env)

        def mount_tidefs(log, *, readonly=False):
            nonlocal owner
            flags = ['--read-only'] if readonly else []
            options = env.copy()
            if arm in ('inline', 'hosted') and not readonly:
                options.update(TIDEFS_QA_DETACHED_FILE_ROOT='1', TIDEFS_QA_DETACHED_FILE_SLOTS='4096')
                if arm == 'hosted':
                    options['TIDEFS_EXPERIMENT_HOST_APPEND_WRITE'] = str(root / 'lane')
            if args.trace and not readonly:
                options.update(LD_PRELOAD=str(args.trace), TIDEFS_QA_MEMBER=str(member),
                               TIDEFS_QA_TRACE=str(args.trace_dir / 'events.bin'),
                               TIDEFS_QA_SYNC_STACKS=str(args.trace_dir / 'sync-stacks.bin'))
            owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                              '-o', 'noatime', *flags, '--devices', member], stdout=log, stderr=log,
                             env=options, stdin=sp.DEVNULL)
            wait_for(point.is_mount, owner)

        def export_zfs():
            if point.is_mount():
                command('umount', '--no-canonicalize', point)
            command('zpool', 'export', name)

        def checker(action, *extra):
            source = args.archive if action == 'extract' else args.oracle
            begin = time.monotonic_ns()
            output = command(sys.executable, CHECK, action, source, point, *extra, timeout=620)
            if args.trace:
                print(json.dumps(dict(action=action, window=[begin, time.monotonic_ns()])), flush=True)
            for line in output.splitlines():
                print(json.dumps(dict(pair=pair, arm=arm, cut=cut, **json.loads(line))), flush=True)

        try:
            with (root / 'owner.log').open('w+b') as log:
                if zfs:
                    command('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', point,
                            '-O', 'atime=off', '-O', 'checksum=blake3', '-O', 'compression=off',
                            '-O', 'dedup=off', '-O', 'recordsize=128K', '-O', 'sync=standard', name, member)
                    zfs_created = True
                    props = dict(line.split('\t') for line in command('zfs', 'get', '-Hp', '-o', 'property,value',
                        'atime,checksum,compression,dedup,recordsize,sync', name).splitlines())
                    assert props == dict(atime='off', checksum='blake3', compression='off', dedup='off',
                                         recordsize='131072', sync='standard'), props
                else:
                    if loop:
                        member = Path(command('losetup', '--find', '--show', '--direct-io=on', image))
                        assert command('losetup', '-nO', 'DIO', member) == '1', member
                    flags = ['--zero'] if loop else ['--file-devices']
                    if loop:
                        command('udevadm', 'settle')
                        # Automatic device probes can briefly lock a fresh loop.
                        # This create failure occurs before any member write.
                        for attempt in range(10):
                            created = sp.run([cli, 'pool', 'create', name, *flags, '--no-mount', '--devices', member],
                                             env=env, text=True, capture_output=True, timeout=60, stdin=sp.DEVNULL)
                            if created.returncode == 0:
                                break
                            if created.stderr.strip() != f'tidefsctl: pool create failed: device {member} is locked by another holder' or attempt == 9:
                                raise RuntimeError(created.stderr.strip())
                            time.sleep(.1)
                    else:
                        ctl('create', name, *flags, '--no-mount', '--devices', member)
                    if arm == 'hosted':
                        lane = root / 'lane'
                        lane.mkdir(mode=0o700)
                        writer = sp.Popen([args.writer, lane, '2'], stdout=log, stderr=log, stdin=sp.DEVNULL)
                        wait_for((lane / 'append-write').is_socket, writer)
                    mount_tidefs(log)
                    ctl('status', name)
                mount = command('findmnt', '-rn', '-M', point, '-o', 'FSTYPE')
                assert mount == ('zfs' if zfs else 'fuse'), mount
                with args.archive.open('rb') as archive:
                    while archive.read(4 << 20):
                        pass
                disk = Path('/sys/dev/block') / command('findmnt', '-rn', '-T', args.scratch, '-o', 'MAJ:MIN') / 'stat'
                before = [int(field) for field in disk.read_text().split()]
                total, steal = cpu()
                checker('extract')
                if cut and not args.loop_pairs:
                    checker('sync-cut', '--owner-pid', str(owner.pid), '--tidefsctl', cli, '--member-file', member)
                else:
                    checker('sync')
                    if cut:
                        owner.kill()
                after = [int(field) for field in disk.read_text().split()]
                delta, late = cpu()
                print(json.dumps(dict(pair=pair, arm=arm, cut=cut, phase='io-through-sync',
                                      steal_pct=round(100 * (late - steal) / max(1, delta - total), 2),
                                      written_sectors=after[6] - before[6], flushes=after[15] - before[15])), flush=True)
                if zfs:
                    export_zfs()
                elif cut:
                    assert owner.wait(timeout=20) == -9
                    command('umount', '--lazy', '--no-canonicalize', point)
                else:
                    ctl('export', name)
                    assert owner.wait(timeout=30) == 0
                assert not point.is_mount()
                begin = time.monotonic()
                if zfs:
                    command('zpool', 'import', '-d', member, '-o', 'cachefile=none', '-o', 'readonly=on', name)
                else:
                    mount_tidefs(log, readonly=True)
                options = command('findmnt', '-rn', '-M', point, '-o', 'OPTIONS').split(',')
                assert 'ro' in options, options
                print(json.dumps(dict(pair=pair, arm=arm, cut=cut, phase='import',
                                      seconds=round(time.monotonic() - begin, 6))), flush=True)
                checker('verify')
                if zfs:
                    export_zfs()
                else:
                    ctl('export', name)
                    assert owner.wait(timeout=30) == 0
        except BaseException:
            print((root / 'owner.log').read_text(errors='replace')[-6000:], file=sys.stderr, flush=True)
            raise
        finally:
            if zfs_created:
                if name in command('zpool', 'list', '-Ho', 'name').splitlines():
                    export_zfs()
            else:
                if owner is not None and owner.poll() is None:
                    owner.kill()
                    owner.wait(timeout=15)
                if point.is_mount():
                    command('umount', '--lazy', '--no-canonicalize', point)
            if writer is not None:
                if writer.poll() is None:
                    writer.terminate()
                try:
                    writer.wait(timeout=10)
                except sp.TimeoutExpired:
                    writer.kill()
                    writer.wait(timeout=10)
            assert not point.is_mount()
            if member != image:
                # Detach only the loop mapping created from this private file.
                if command('losetup', '-j', image).split(':', 1)[0] != str(member):
                    raise RuntimeError(f'not detaching unexpected loop mapping: {member}')
                command('losetup', '--detach', member)
                command('udevadm', 'settle')
                assert not command('losetup', '-j', image)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('scratch', 'archive', 'oracle', 'stock', 'candidate', 'writer'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve(strict=True))
    parser.add_argument('--member-mib', type=int, default=2048)
    parser.add_argument('--pairs', type=int, choices=range(1, 4), default=3)
    parser.add_argument('--loop-pairs', action='store_true',
                        help='compare stock regular file vs direct-I/O loop over the same ext4 backing')
    parser.add_argument('--owner-cuts', action='store_true', help='also kill the stock and hosted TideFS owners after sync')
    parser.add_argument('--trace', type=lambda s: Path(s).resolve(strict=True),
                        help='trace one stock owner-cut run with hosted-singleton/trace.c')
    parser.add_argument('--trace-dir', type=lambda s: Path(s).resolve(strict=True))
    args = parser.parse_args()
    if (os.geteuid() != 0 or os.readlink('/proc/self/ns/mnt') == os.readlink('/proc/1/ns/mnt')
            or not args.scratch.is_mount() or command('findmnt', '-rn', '-M', args.scratch, '-o', 'FSTYPE') != 'ext4'
            or not 2048 <= args.member_mib <= 4096 or command('zpool', 'list', '-Ho', 'name')
            or Path('/run/tidefs').is_symlink() or not Path('/run/tidefs').is_dir()):
        parser.error('use a private mount namespace, a disposable ext4 mount, an empty /run/tidefs, and no active ZFS pools')
    if any(Path('/run/tidefs').iterdir()):
        parser.error('TideFS runtime directory is not empty')
    if any(p.is_relative_to(args.scratch) for p in (args.archive, args.oracle, args.stock, args.candidate, args.writer)):
        parser.error('inputs and binaries must be outside scratch')
    if args.loop_pairs:
        if args.trace or args.trace_dir:
            parser.error('loop pairs do not use the attribution interposer')
        for pair in range(1, args.pairs + 1):
            arms = ('stock', 'stock-loop')
            for arm in (arms if pair % 2 else reversed(arms)):
                compare(args, arm, pair, cut=args.owner_cuts)
        return 0
    if args.trace or args.trace_dir:
        if (not args.trace or not args.trace_dir or args.trace_dir.is_relative_to(args.scratch)
                or not args.trace_dir.is_dir() or any(args.trace_dir.iterdir())):
            parser.error('trace requires the compiled interposer and an empty output directory outside scratch')
        compare(args, 'stock', 0, cut=True)
        return 0
    failures = 0
    tests = [(pair, arm, False) for pair, order in enumerate(ORDERS[:args.pairs], 1) for arm in order]
    if args.owner_cuts:
        tests.extend((0, arm, True) for arm in ('stock', 'hosted'))
    for pair, arm, cut in tests:
        try:
            compare(args, arm, pair, cut=cut)
        except sp.CalledProcessError as error:
            # Keep completed controls and failed attempts. Do not retry a syscall.
            print(json.dumps(dict(pair=pair, arm=arm, cut=cut, phase='failure',
                                  command=[str(arg) for arg in error.cmd], status=error.returncode)), flush=True)
            if command('zpool', 'list', '-Ho', 'name') or any(Path('/sys/fs/fuse/connections').iterdir()):
                raise
            failures += 1
    return int(failures != 0)


if __name__ == '__main__':
    sys.exit(main())
