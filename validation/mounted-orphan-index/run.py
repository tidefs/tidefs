#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare physical orphan-index births and mounted recovery on private media."""

import argparse
import concurrent.futures as futures
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import struct
import subprocess as sp
import tempfile
import time


MASK = (1 << 64) - 1


def name_key(name):
    # record_wire::name_key, for this pinned root-filesystem object only.
    wire = len(name).to_bytes(8, 'little') + name
    lanes = []
    for i in range(1, 5):
        state = 0xcbf29ce484222325 ^ 0x5649424546534b31 ^ ((i * 0x9e3779b97f4a7c15) & MASK)
        for byte in wire:
            state = ((state ^ byte) * 0x100000001b3) & MASK
            state ^= ((state << 23) & MASK) | (state >> 41)
        lanes.append(state)
    return struct.pack('<QQQQ', *lanes)


KEY = name_key(b'tidefs.local-filesystem.v1.orphan-index')


def births(member):
    # This sees physical append births, not a recovered Store index. Require
    # the exact body key or a receipt whose checked wire prefix names it.
    bodies, receipts = {}, set()
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        start = 0
        while (pos := media.find(b'VLOSREC1', start)) != -1:
            start = pos + 8
            if pos + 96 > len(media) or media[pos+10:pos+15] != b'\x01\x00\x60\x00\x00':
                continue
            seq, length = struct.unpack_from('<QQ', media, pos + 16)
            if media[pos+56:pos+88] == KEY:
                count = struct.unpack_from('<I', media, pos + 96)[0]
                assert length == 12 + count * 40 and 0 < count <= 2, (seq, length, count)
                bodies[seq] = tuple(struct.unpack_from('<Q', media, pos + 108 + i * 40)[0]
                                    for i in range(count))
            elif (media[pos+56:pos+64] == b'TFSPRCPT' and length >= 58
                  and media[pos+96:pos+104] in (b'TFSPRC2\0', b'TFSPRC3\0') and media[pos+104:pos+136] == KEY):
                receipts.add(seq)
    return bodies, receipts


def data(label):
    return hashlib.shake_256(label.encode()).digest(65536)


def write_sync(path, value):
    with path.open('wb', buffering=0) as f:
        assert f.write(value) == len(value)
        os.fsync(f.fileno())


def selection(member):
    with member.open('rb') as f:
        choices = [os.pread(f.fileno(), 216, i) for i in (282624, 286720, 290816)]
    assert len(choices[0]) == 216 and len(set(choices)) == 1, [row[:16].hex() for row in choices]
    return struct.unpack_from('<QQ', choices[0])


def run(cli, scratch, expected, fault, once, hold, damage):
    with tempfile.TemporaryDirectory(prefix='orphan-index.', dir=scratch) as root:
        base = Path(root)
        name = 'orphanqa'
        point = base / 'mount'
        point.mkdir()
        member = base / 'member'
        with member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 256 << 20)
            os.fsync(f.fileno())
        env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
        env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '43' * 32
        arm = base / 'arm-read'
        release = base / 'release-read'
        injected = fault is not None and expected == 'project'
        report = base / ('provider.log' if injected else 'live.log')
        provider = None
        owner = None
        held = []

        def ctl(*args):
            return sp.run([cli, 'pool', *args], env=env, stdin=sp.DEVNULL, check=True,
                          stdout=sp.PIPE, timeout=30).stdout

        def logical_used():
            args = [cli, 'filesystem', 'get', name, 'space.logical_used', '--json']
            report = json.loads(sp.check_output(args, env=env, timeout=30))
            return report['value']

        def mount(phase, readonly=False):
            nonlocal owner
            flags = ['--read-only'] if readonly else []
            child_env = env if injected or fault is None or phase != 'live' else dict(
                env, LD_PRELOAD=str(fault), TIDEFS_TEST_ORPHAN_ARM=str(arm),
                TIDEFS_TEST_ORPHAN_MEMBER=str(member))
            with (base / (phase + '.log')).open('wb') as log:
                owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                                  point, '-o', 'noatime', *flags, '--devices', member],
                                 env=child_env, stdout=log, stderr=log, stdin=sp.DEVNULL)
            until = time.monotonic() + 20
            while not point.is_mount():
                assert owner.poll() is None and time.monotonic() < until, log.name
                time.sleep(.025)
            # FUSE can already be visible while the live owner is busy.
            # Only startup status is retryable, never an I/O or a sync.
            while True:
                left = until - time.monotonic()
                assert owner.poll() is None and point.is_mount() and left > 0, log.name
                status = sp.run([cli, 'pool', 'status', name, '--json'], env=env,
                                stdin=sp.DEVNULL, capture_output=True, timeout=left)
                if status.returncode == 0:
                    if provider is not None:
                        assert provider.poll() is None
                        assert json.loads(status.stdout)['host_io']['provider_pid'] == provider.pid
                    break
                refusal = json.loads(status.stdout)
                if not (status.returncode == 1 and refusal.get('kind') == 'owner_busy'
                        and refusal.get('retryable') is True):
                    status.check_returncode()
                time.sleep(.025)

        def export():
            nonlocal owner
            ctl('export', name, '--devices', member)
            assert owner.wait(timeout=20) == 0
            owner = None
            assert not point.is_mount()

        def detach():
            sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)

        def cut():
            nonlocal owner
            owner.kill()
            assert owner.wait(timeout=15) == -9
            owner = None
            detach()

        def unlink_open(path):
            fd = os.open(path, os.O_RDONLY)
            held.append(fd)
            ino = os.fstat(fd).st_ino
            path.unlink()
            assert os.fstat(fd).st_nlink == 0 and not path.exists()
            return ino

        def dir_sync():
            fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)

        def start_provider():
            nonlocal provider
            # A normal owner deliberately clears the provider environment.
            # Start only our own isolated provider, before even creating this
            # Pool, and confirm the foreground registration by SO_PEERCRED.
            address = Path('/run/tidefs/host-io/register')
            assert not address.exists() and not address.is_symlink()
            with report.open('xb') as log:
                provider = sp.Popen(['tidefs-io'], executable=cli, stdin=sp.DEVNULL, stdout=log, stderr=log,
                                    env={'LD_PRELOAD': str(fault), 'TIDEFS_TEST_ORPHAN_MEMBER': str(member),
                                         'TIDEFS_TEST_ORPHAN_ARM': str(arm), 'TIDEFS_TEST_ORPHAN_RELEASE': str(release)})
            until = time.monotonic() + 10
            while not address.is_socket():
                assert provider.poll() is None and time.monotonic() < until
                time.sleep(.01)

        def held_sync(fd, observer):
            nonlocal provider
            # Do not fork while a writer is open: closing an inherited
            # description can issue an extra FUSE_FLUSH. The sampler was
            # started before opening any mounted file.
            def status(*, selecting=True):
                cmd = [cli, 'pool', 'status', name, '--json']
                row = json.loads(sampler.submit(sp.check_output, cmd, timeout=3, env=env).result(timeout=4))
                assert row['pid'] == owner.pid and row['host_io']['provider_pid'] == provider.pid
                service = row['host_io']
                if selecting:
                    assert service['selecting'] and service['lanes']['barrier']['held'] == 1, service
                return service['lanes']

            issued = status(selecting=False)['barrier']
            with futures.ThreadPoolExecutor(2) as clients:
                waiting = clients.submit(os.fsync, fd)
                try:
                    limit = time.monotonic() + 8
                    while 'held selected root ' not in report.read_text():
                        if waiting.done():
                            raise AssertionError(('missed post-selection read', previous, selection(member),
                                                  waiting.exception(), issued, status(selecting=False)['barrier']))
                        assert time.monotonic() < limit and provider.poll() is None
                        time.sleep(.005)
                    before = status()
                    assert clients.submit(os.pread, observer, 65536, 0).result(timeout=4) == data('guard')
                    after = status()
                    assert after['read']['terminal'] > before['read']['terminal'], (before, after)
                    assert before['barrier'] == after['barrier'] and not waiting.done()
                    if hold == 'loss':
                        provider.kill()
                        assert provider.wait(timeout=5) == -9
                        provider = None
                    else:
                        release.touch(exist_ok=False)
                    try:
                        waiting.result(timeout=8)
                    except OSError as error:
                        assert hold == 'loss' and error.errno == errno.EIO, error
                    else:
                        assert hold == 'release', 'acknowledged without a member observation'
                finally:
                    release.touch()
            assert report.read_text().count('held selected root ') == 1

        sampler = None
        try:
            if injected:
                start_provider()
            if hold:
                sampler = futures.ProcessPoolExecutor(1)
                sampler.submit(os.getpid).result(timeout=5)
            ctl('create', name, '--file-devices', '--no-mount', '--devices', member)
            mount('live')
            guard, peer, first, second = [point / p for p in ('guard', 'peer', 'first', 'second')]
            for path in (guard, peer, first, second):
                write_sync(path, data(path.name))
            first_ino = unlink_open(first)
            dir_sync()
            before = births(member)
            if expected == 'project':
                assert before == ({}, set()), before
            else:
                assert before[0][max(before[0])] == (first_ino,) and before[1], before
            latencies_ms = []
            for i in range(8):
                t = time.monotonic_ns()
                write_sync(peer, data(f'peer-{i}'))
                latencies_ms.append((time.monotonic_ns() - t) / 1e6)
            after = births(member)
            body_delta = sorted(set(after[0]) - set(before[0]))
            receipt_delta = sorted(after[1] - before[1])
            print(f'{expected}: bodies {body_delta}, receipts {receipt_delta}, '
                  f'peer write+sync ms {[round(v, 2) for v in latencies_ms]}', flush=True)
            if expected == 'rewrite':
                assert len(body_delta) == len(receipt_delta) == 8
            else:
                assert before == after, (before, after)
            assert os.pread(held[0], 65536, 0) == data('first')
            if fault is not None:
                if expected != 'project':
                    header = struct.pack('<Q', max(before[0]))
                    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                        offsets = []
                        start = 0
                        while (pos := media.find(b'VLOSREC1', start)) != -1:
                            start = pos + 8
                            if media[pos+16:pos+24] == header and media[pos+56:pos+88] == KEY:
                                offsets.append(pos)
                    assert len(offsets) == 1, offsets
                    target = 'marker ' + str(offsets[0])
                if hold:
                    observer = os.open(guard, os.O_RDONLY)
                    held.append(observer)
                    os.posix_fadvise(observer, 0, 0, os.POSIX_FADV_DONTNEED)
                fd = os.open(peer, os.O_RDWR)
                try:
                    assert os.write(fd, data('fault-selected')) == 65536
                    if expected == 'project':
                        # Bind the fault to the actual predecessor at submission,
                        # after opening/dropping guard pages and issuing WRITE.
                        previous = selection(member)
                        mode = damage or ('hold' if hold else 'once' if once else 'root')
                        target = f'{mode} {previous[0] + 1}'
                    pending = base / 'fault.new'
                    pending.write_text(target)
                    pending.replace(arm)
                    if hold:
                        held_sync(fd, observer)
                    elif once:
                        os.fsync(fd)
                    for attempt in (() if once or hold else (0, 1)):
                        try:
                            os.fsync(fd)
                        except OSError as error:
                            assert error.errno == errno.EIO, error
                            if attempt == 0:
                                assert not arm.exists(), 'error before the requested read'
                                hits = report.read_text().count('selected frame retry')
                        else:
                            raise AssertionError(f'failed post-selection read acknowledged fsync {attempt}')
                finally:
                    try:
                        os.close(fd)
                    except OSError as error:
                        assert not once and hold != 'release' and error.errno == errno.EIO, error
                log = report.read_text()
                what = 'changed copy' if damage else 'pread EIO'
                lines = [line for line in log.splitlines() if line.startswith(f'{target} {what} at ')]
                assert not arm.exists() and len(lines) == int(not hold), lines
                if expected == 'project' and not hold:
                    offset, count = lines[0].split()[-2:]
                    assert int(count.split('=')[1]) > 96
                    retry = f'selected frame retry offset={offset} count=96 blocked={int(not once)}'
                    assert log.count(retry) == int(not damage), log
                    if damage:
                        assert hits == 0, 'bad verified frame was retried as a transfer failure'
                    if not once:
                        assert hits == log.count('selected frame retry'), 'fenced sync retried the member'
                    elif peer.read_bytes() != data('fault-selected'):
                        raise AssertionError('verified retry lost the new bytes')
                assert births(member) == after
                cut()
                mount('fault-reopen')
                assert logical_used() == 3 * 65536
                assert {x.name for x in point.iterdir()} == {'guard', 'peer', 'second'}
                assert peer.read_bytes() == data('fault-selected')
                assert guard.read_bytes() == data('guard') and second.read_bytes() == data('second')
                export()
                outcome = ('EIO on changed ' + damage + ' without retry' if damage else
                           'independent read before ' + hold if hold else
                           'verified split retry' if once else 'EIO on sync and retry')
                print(f'read fault: {outcome}, no index rewrite, exact selected data', flush=True)
                return
            second_ino = unlink_open(second)
            dir_sync()
            changed = births(member)
            if expected == 'project':
                assert changed == before
            else:
                assert after[1] < changed[1], (after, changed)
                assert set(changed[0][max(changed[0])]) == {first_ino, second_ino}, changed
            assert os.pread(held[1], 65536, 0) == data('second')
            assert logical_used() == 262144
            # Keep both handles until owner loss; do not let their close do cleanup.
            cut()
            while held:
                try:
                    os.close(held.pop())
                except OSError as error:
                    assert error.errno == errno.ENOTCONN, error
            for phase in ('readonly', 'writable'):
                mount(phase, readonly=phase == 'readonly')
                assert {x.name for x in point.iterdir()} == {'guard', 'peer'}
                assert guard.read_bytes() == data('guard') and peer.read_bytes() == data('peer-7')
                assert logical_used() == (262144 if phase == 'readonly' else 131072)
                if phase == 'writable':
                    for p in (first, second):
                        write_sync(p, data('replacement-' + p.name))
                        assert p.stat().st_ino not in {first_ino, second_ino}
                        assert p.read_bytes() == data('replacement-' + p.name)
                    dir_sync()
                    export()
                else:
                    cut()
            if expected == 'project':
                assert births(member) == before
            print(f'{expected}: reopens exact; usage 262144 -> 131072; both names reusable', flush=True)
        except BaseException:
            for log in sorted(base.glob('*.log')):
                print(f'--- {log.name} ---\n{log.read_text()[-5000:]}', flush=True)
            raise
        finally:
            if sampler is not None:
                sampler.shutdown()
            if owner is not None:
                owner.kill()
                owner.wait(timeout=15)
            if provider is not None:
                provider.kill()
                provider.wait(timeout=5)
            if point.is_mount():
                detach()
            for fd in held:
                try:
                    os.close(fd)
                except OSError as error:
                    assert error.errno == errno.ENOTCONN, error


def reference(scratch):
    with tempfile.TemporaryDirectory(prefix='orphan-zfs.', dir=scratch) as root:
        base = Path(root)
        point = base / 'mount'
        point.mkdir()
        member = base / 'member'
        with member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 256 << 20)
            os.fsync(f.fileno())
        name = 'orphanqa'
        sp.run(['zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none',
                '-O', 'atime=off', '-O', 'compression=off', '-O', 'recordsize=64K',
                '-m', point, name, member], check=True, timeout=30)
        try:
            guard, peer, first, second = [point / p for p in ('guard', 'peer', 'first', 'second')]
            for path in (guard, peer, first, second):
                write_sync(path, data(path.name))
            with first.open('rb', buffering=0) as held:
                first.unlink()
                fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    os.fsync(fd)
                finally:
                    os.close(fd)
                times = []
                for i in range(8):
                    t = time.monotonic_ns()
                    write_sync(peer, data(f'peer-{i}'))
                    times.append((time.monotonic_ns() - t) / 1e6)
                print(f'zfs: peer write+sync ms {[round(v, 2) for v in times]}', flush=True)
                assert held.read() == data('first') and not first.exists()
                with second.open('rb', buffering=0) as hold_second:
                    second.unlink()
                    fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
                    try:
                        os.fsync(fd)
                    finally:
                        os.close(fd)
                    assert hold_second.read() == data('second') and not second.exists()
        finally:
            sp.run(['zpool', 'export', name], check=True, timeout=30)
        sp.run(['zpool', 'import', '-o', 'readonly=on', '-o', 'cachefile=none',
                '-d', member, name], check=True, timeout=30)
        try:
            assert {x.name for x in point.iterdir()} == {'guard', 'peer'}
            assert guard.read_bytes() == data('guard') and peer.read_bytes() == data('peer-7')
        finally:
            sp.run(['zpool', 'export', name], check=True, timeout=30)
        print('zfs: clean reopen exact', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('expected', choices=['rewrite', 'reuse', 'project', 'zfs'])
    parser.add_argument('--fault', type=Path)
    parser.add_argument('--once', action='store_true', help='allow the split retry after one failed root transfer')
    parser.add_argument('--hold', choices=['release', 'loss'], help='stop the real provider on the selected root read')
    parser.add_argument('--damage', choices=['badroot', 'quota'], help='change returned bytes, not the member')
    args = parser.parse_args()
    if args.damage and (args.fault is None or args.expected != 'project' or args.once or args.hold):
        parser.error('--damage requires project and --fault without --once or --hold')
    if args.hold and (args.fault is None or args.expected != 'project' or args.once):
        parser.error('--hold requires project and --fault without --once')
    if args.once and (args.fault is None or args.expected != 'project'):
        parser.error('--once requires project and --fault')
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run').is_mount() and args.cli.is_file()
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    if args.expected == 'zfs':
        reference(args.scratch)
    else:
        run(args.cli.resolve(), args.scratch, args.expected, args.fault and args.fault.resolve(), args.once, args.hold, args.damage)
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
