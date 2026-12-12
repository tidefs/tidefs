#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Hold an exact hosted append and check which Pool can finish an ordinary fsync."""

import argparse
import errno
import hashlib
import os
from pathlib import Path
import secrets
import signal
from select import select
import subprocess as sp
import tempfile
import time

PAYLOAD = hashlib.shake_256(b'foreground append width').digest(131072)
GUARD = PAYLOAD[::-1]
UNIT_GUARD = GUARD + hashlib.shake_256(b'host unit guard tail').digest((1 << 20) - len(GUARD))
SAME_MOUNT_GUARD = UNIT_GUARD[::-1]


def until(predicate, witness, timeout=5):
    start = time.monotonic()
    while not predicate():
        assert witness.poll() is None and time.monotonic() - start < timeout, 'fixture event timed out'
        time.sleep(.01)


def scenario(cli, provider_bin, scratch, width, owner_loss, read_progress, timed_out, interrupt, read_provider_bin, read_width, units, unit_fault, same_mount_reads):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    if units:
        env.update(TIDEFS_EXPERIMENT_CONTENT_UNITS='1', TIDEFS_CONTENT_CHUNK_SIZE=str(1 << 20))
    guard_bytes = UNIT_GUARD if units else GUARD
    with tempfile.TemporaryDirectory(prefix='append-width-', dir=scratch) as root:
        row = Path(root)
        names = ['qawrite' + secrets.token_hex(4) for _ in range(2)]
        points = [row / f'mount{i}' for i in range(2)]
        members = [row / f'member{i}' for i in range(2)]
        sockets = row / 'io'
        sockets.mkdir(mode=0o700)
        held, peer, release = [row / key for key in ('held', 'peer', 'release')]
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        owners, jobs = [], []
        provider = reader = None
        read_held = row / 'read-held'
        read_release = row / 'read-release'
        read_peer = row / 'read-peer'
        read_gate = None
        if read_provider_bin:
            os.mkfifo(read_release, 0o600)
            read_gate = os.open(read_release, os.O_RDWR | os.O_NONBLOCK)

        def ctl(*args):
            result = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=20)
            assert result.returncode == 0, (args, result.stderr)

        def mount(index, stage, hosted=False, readonly=False):
            config = dict(env, TIDEFS_EXPERIMENT_HOST_APPEND_WRITE=str(sockets)) if hosted else env
            opts = ['--read-only'] if readonly else []
            if hosted and read_provider_bin:
                config['TIDEFS_EXPERIMENT_HOST_FILE_READ'] = str(sockets)
                opts.extend(['-o', 'noatime'])
                if same_mount_reads:
                    config['TIDEFS_EXPERIMENT_HOST_READ_WIDTH'] = '2'
                    config['TIDEFS_EXPERIMENT_HOST_RECLAIM_JOIN'] = '1'
            log = row / f'{stage}-{index}.log'
            with log.open('xb') as out:
                owner = sp.Popen([cli, 'pool', 'import', names[index], '--foreground', '--mountpoint',
                                  points[index], *opts, '--devices', members[index]], env=config,
                                 stdout=out, stderr=sp.STDOUT)
            owners.append(owner)
            until(lambda: os.path.ismount(points[index]), owner)
            until(lambda: sp.run([cli, 'pool', 'status', names[index]], env=env, stdout=sp.DEVNULL,
                                stderr=sp.DEVNULL, timeout=3).returncode == 0, owner)
            return owner

        def unmount(index, owner):
            ctl('pool', 'export', names[index])
            assert owner.wait(timeout=10) == 0 and not os.path.ismount(points[index])

        def expect(process, message):
            assert select([process.stdout], [], [], 3)[0] and process.stdout.readline() == message, message

        def request(index, operation):
            point = points[index] / {'read-peer': 'same-mount-guard', 'read': 'guard', 'read-loss': 'guard', 'read-fenced': 'guard', 'read-eio': 'guard', 'rename': 'warm'}.get(operation, 'payload')
            process = sp.Popen(['python3', __file__, 'actor', operation, point], stdin=sp.PIPE,
                               stdout=sp.PIPE, env=env, bufsize=0)
            jobs.append(process)
            expect(process, b'open\n')
            return process

        def start(process):
            process.stdin.write(b'g')
            process.stdin.flush()
            expect(process, b'issued\n')

        try:
            for i, member in enumerate(members):
                points[i].mkdir()
                with member.open('xb') as image:
                    image.truncate(256 << 20)
                ctl('pool', 'create', names[i], '--file-devices', '--no-mount', '--devices', member)
                owner = mount(i, 'seed')
                (points[i] / 'payload').touch(exist_ok=False)
                with (points[i] / 'guard').open('xb', buffering=0) as file:
                    assert file.write(guard_bytes) == len(guard_bytes)
                    os.fsync(file.fileno())
                if same_mount_reads and i == 0:
                    with (points[i] / 'same-mount-guard').open('xb', buffering=0) as file:
                        assert file.write(SAME_MOUNT_GUARD) == len(SAME_MOUNT_GUARD)
                        os.fsync(file.fileno())
                unmount(i, owner)
            active = [mount(i, 'active', hosted=True) for i in range(2)]
            if read_progress:
                # Writable import skips the previous receipt ceiling. Let a
                # native append fund its new ceiling before testing a parked
                # write, which does not renew authority while in flight.
                for point in points:
                    with (point / 'warm').open('xb', buffering=0) as file:
                        file.write(b'native generation warmup')
                        os.fsync(file.fileno())
            marks = dict(QA_APPEND_A=str(members[0]), QA_APPEND_B=str(members[1]),
                         QA_APPEND_HELD=str(held), QA_APPEND_RELEASE=str(release), QA_APPEND_PEER=str(peer))
            with (row / 'provider.log').open('xb') as log:
                provider = sp.Popen([provider_bin, sockets, str(width)], env=dict(env, **marks),
                                    stdout=log, stderr=sp.STDOUT)
            until((sockets / 'append-write').is_socket, provider)
            if read_provider_bin:
                read_marks = dict(QA_READ_MEMBER=str(members[0]), QA_READ_HELD=str(read_held),
                                  QA_READ_RELEASE=str(read_release), QA_READ_PEER_MEMBER=str(members[1]),
                                  QA_READ_PEER=str(read_peer))
                if units:
                    read_marks['QA_READ_UNIT'] = '1'
                if same_mount_reads:
                    read_marks['QA_READ_SECOND'] = str(read_peer)
                with (row / 'reader.log').open('xb') as log:
                    reader = sp.Popen([read_provider_bin, sockets, str(read_width)], env=dict(env, **read_marks),
                                      stdout=log, stderr=sp.STDOUT)
                until((sockets / 'manifest-read').is_socket, reader)
            assert active[0].pid != active[1].pid
            # A fresh stat of a mounted root can wait behind its sync. Pin
            # the fixture's fusectl paths before it starts either writer.
            waiting = [Path(f'/sys/fs/fuse/connections/{os.minor(point.stat().st_dev)}/waiting')
                       for point in points]
            mutation = request(0, 'rename') if read_progress and not owner_loss else None
            a = request(0, 'deadline' if timed_out else 'owner-loss' if owner_loss else 'interrupt' if interrupt else 'sync')
            b = request(1, 'sync')
            for process in (a, b):
                process.stdin.write(b'w')
                process.stdin.flush()
                expect(process, b'staged\n')
            guard = (request(0, 'read-loss') if read_progress else None) if owner_loss else request(0, 'read-eio' if unit_fault else 'read')
            peer_guard = request(0, 'read-peer') if same_mount_reads else request(1, 'read') if read_provider_bin else None
            begun = time.monotonic()
            start(a)
            until(held.is_file, a)
            if mutation:
                start(mutation)
            if guard:
                start(guard)
                if read_progress:
                    if read_provider_bin:
                        until(read_held.is_file, guard, timeout=1.5)
                        assert not select([guard.stdout], [], [], .1)[0]
                        assert a.poll() is None
                        start(peer_guard)
                        if read_width == 1:
                            if not same_mount_reads:
                                until(lambda: int(waiting[1].read_text()) > 0, peer_guard, timeout=.5)
                            assert not select([peer_guard.stdout], [], [], .15)[0] and not read_peer.exists()
                        else:
                            until(lambda: read_peer.is_file() and (not same_mount_reads or read_peer.stat().st_size != 0),
                                  peer_guard, timeout=.75)
                            expect(peer_guard, b'exact\n')
                        assert a.poll() is None and not select([guard.stdout], [], [], 0)[0]
                        if unit_fault:
                            # The marker follows exact worker admission and precedes splice.
                            frame = int(read_held.read_text())
                            with members[0].open('r+b', buffering=0) as image:
                                at = frame + 96 + 44 + 8192
                                original = os.pread(image.fileno(), 1, at)
                                assert original == GUARD[8192:8193]
                                changed = bytes([original[0] ^ 1])
                                assert os.pwrite(image.fileno(), changed, at) == 1
                                try:
                                    os.write(read_gate, b'g')
                                    expect(guard, b'eio\n')
                                finally:
                                    assert os.pwrite(image.fileno(), original, at) == 1
                        else:
                            os.write(read_gate, b'g')
                        if read_width == 1:
                            expect(peer_guard, b'exact\n')
                        assert read_peer.is_file()
                        if not same_mount_reads:
                            assert peer_guard.wait(timeout=3) == 0
                        print(f'read width={read_width}: peer {"waited for read A" if read_width == 1 else "read before read A release"}', flush=True)
                    if unit_fault:
                        print('first-unit read returned EIO after corruption; restored the byte', flush=True)
                    else:
                        expect(guard, b'exact\n')
                    if read_provider_bin and not unit_fault:
                        print('exact hosted file worker served A guard before A write release', flush=True)
                    # The read replied, but FLUSH/RELEASE may park until A drains.
                    assert a.poll() is None
                    if same_mount_reads:
                        assert not select([a.stdout], [], [], 0)[0], 'write fsync replied before gate release'
                        assert int(read_held.read_text()) != int(read_peer.read_text())
                        print(f'both exact same-mount reads returned under held write; offsets {read_held.read_text()} {read_peer.read_text()}',
                              flush=True)
            start(b)
            if width == 1:
                until(lambda: int(waiting[1].read_text()) > 0, b, timeout=2)
                time.sleep(.3)
                assert not peer.exists() and b.poll() is None
            else:
                until(peer.is_file, b, timeout=3)
                assert b.wait(timeout=3) == 0
            assert a.poll() is None
            if mutation:
                assert not select([mutation.stdout], [], [], .1)[0], 'rename bypassed the reserved write'
            if owner_loss:
                if timed_out:
                    assert select([a.stdout], [], [], 7)[0] and a.stdout.readline() == b'failed twice\n'
                    assert 4.5 <= time.monotonic() - begun <= 8
                    assert a.wait(timeout=3) == 0 and active[0].poll() is None
                    assert provider.poll() is None
                    second_read = request(0, 'read-fenced')
                    start(second_read)
                    expect(second_read, b'exact\n')
                    expect(second_read, b'fenced close\n')
                    assert second_read.wait(timeout=3) == 0
                    print('fsync expired and retry returned EIO before release; live owner still served exact guard bytes', flush=True)
                active[0].kill()
                assert active[0].wait(timeout=3) == -signal.SIGKILL
                if not timed_out:
                    expect(a, b'disconnected\n')
                    assert a.wait(timeout=3) == 0
                if guard:
                    assert guard.wait(timeout=3) == 0
                sp.run(['umount', points[0]], check=True, timeout=5)

                def digest():
                    with members[0].open('rb') as image:
                        return hashlib.file_digest(image, 'sha256').digest()

                before = digest()
                denied = sp.run([cli, 'pool', 'import', names[0], '--foreground', '--no-mount',
                                 '--read-only', '--devices', members[0]], env=env,
                                text=True, capture_output=True, timeout=5)
                assert denied.returncode != 0 and 'delegated member I/O in flight' in denied.stderr, denied.stderr
                assert digest() == before and provider.poll() is None
                print('read-only takeover refused without changing the member while A was held', flush=True)
                os.write(gate, b'g')
                # Observe release of the original import claim itself, without
                # taking or modifying a live Pool label as a polling side effect.
                for attempt in range(20):
                    log = row / f'takeover-{attempt}.log'
                    with log.open('xb') as out:
                        observation = sp.Popen([cli, 'pool', 'import', names[0], '--foreground', '--read-only',
                                                '--mountpoint', points[0], '--devices', members[0]], env=env,
                                               stdout=out, stderr=sp.STDOUT)
                    owners.append(observation)
                    deadline = time.monotonic() + 1
                    while not os.path.ismount(points[0]) and observation.poll() is None and time.monotonic() < deadline:
                        time.sleep(.025)
                    if observation.poll() is None:
                        until(lambda: os.path.ismount(points[0]), observation)
                        until(lambda: sp.run([cli, 'pool', 'status', names[0]], env=env, stdout=sp.DEVNULL,
                                            stderr=sp.DEVNULL, timeout=3).returncode == 0, observation)
                        break
                    assert 'delegated member I/O in flight' in log.read_text(), log.read_text()
                else:
                    raise AssertionError('write custody did not drain')
                post_drain = digest()
                assert post_drain != before, 'released worker did not actually write the prefix'
                assert (points[0] / 'payload').read_bytes() == b''
                assert (points[0] / 'guard').read_bytes() == guard_bytes
                unmount(0, observation)
                assert provider.poll() is None and digest() == post_drain
                unmount(1, active[1])
                recovered = mount(1, 'reopen', readonly=True)
                assert (points[1] / 'payload').read_bytes() == PAYLOAD
                assert (points[1] / 'guard').read_bytes() == guard_bytes
                unmount(1, recovered)
                print('same worker drained after owner death; recovered exact A predecessor and B successor', flush=True)
                return
            if not read_progress:
                assert not select([guard.stdout], [], [], .25)[0]
            if interrupt:
                # Wait until the actor has entered the actual fsync syscall.
                def in_sync():
                    return Path(f'/proc/{a.pid}/wchan').read_text() in ('request_wait_answer', 'fuse_simple_request')

                until(in_sync, a, timeout=1)
                a.send_signal(signal.SIGUSR1)
                assert not select([a.stdout], [], [], .2)[0], 'interrupt freed custody before the release'
                os.write(gate, b'g')
                expect(a, b'interrupted\n')
                # The live buffer remains intact. Retry without an interrupt
                # through the ordinary fsync and check persistence on reopen.
                a.stdin.write(b'r')
                a.stdin.flush()
                expect(a, b'retry synced\n')
                print('interrupted fsync joined its worker; retry synced on the same live owner', flush=True)
            else:
                os.write(gate, b'g')
            assert a.wait(timeout=5) == 0 and b.wait(timeout=5) == 0 and peer.exists()
            if not read_progress:
                expect(guard, b'exact\n')
            assert guard.wait(timeout=5) == 0
            if same_mount_reads:
                expect(a, b'synced\n')
                assert peer_guard.wait(timeout=5) == 0
            if mutation:
                expect(mutation, b'renamed\n')
                assert mutation.wait(timeout=5) == 0
            outcome = 'returned EIO' if unit_fault else 'read before release' if read_progress else 'waited'
            print(f'width={width}: B {"waited for release" if width == 1 else "synced before release"}; A guard {outcome}', flush=True)
            for i in range(2):
                unmount(i, active[i])
                owner = mount(i, 'reopen', readonly=True)
                assert (points[i] / 'payload').read_bytes() == PAYLOAD
                assert (points[i] / 'guard').read_bytes() == guard_bytes
                if same_mount_reads and i == 0:
                    assert (points[i] / 'same-mount-guard').read_bytes() == SAME_MOUNT_GUARD
                if mutation and i == 0:
                    assert not (points[i] / 'warm').exists()
                    assert (points[i] / 'renamed').read_bytes() == b'native generation warmup'
                unmount(i, owner)
            if mutation:
                print('same-mount rename waited for release and persisted the exact source bytes')
            print('both Pools reopened with exact payload and guard bytes')
        except Exception:
            for log in sorted(row.glob('*.log')):
                print(f'{log.name}: {log.read_text()[-4000:]}', flush=True)
            raise
        finally:
            os.close(gate)
            if read_gate is not None:
                os.close(read_gate)
            for process in [*jobs, provider, reader, *owners]:
                if process is not None and process.poll() is None:
                    process.kill()
                    process.wait(timeout=8)
            for point in points:
                if sp.run(['findmnt', '-rn', '-M', point], stdout=sp.DEVNULL, timeout=5).returncode == 0:
                    sp.run(['umount', point], check=True, timeout=10)


def actor(operation, path):
    import mmap
    import sys
    path = Path(path)
    flags = os.O_RDONLY | os.O_DIRECT if operation.startswith('read') else (
        os.O_RDONLY if operation == 'rename' else os.O_RDWR)
    fd = os.open(path, flags)
    disconnected = (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO)
    try:
        print('open', flush=True)
        if operation in ('sync', 'owner-loss', 'deadline', 'interrupt'):
            assert sys.stdin.buffer.read(1) == b'w'
            assert os.write(fd, PAYLOAD) == len(PAYLOAD)
            print('staged', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        if operation == 'interrupt':
            import ctypes
            signal.signal(signal.SIGUSR1, lambda *_: None)
            signal.siginterrupt(signal.SIGUSR1, True)
            sync = ctypes.CDLL(None, use_errno=True).fsync
            sync.argtypes = [ctypes.c_int]
            sync.restype = ctypes.c_int
        print('issued', flush=True)
        if operation == 'interrupt':
            # Python's os.fsync may retry EINTR, obscuring the kernel reply.
            assert sync(fd) == -1 and ctypes.get_errno() == errno.EINTR
            print('interrupted', flush=True)
            assert sys.stdin.buffer.read(1) == b'r'
            os.fsync(fd)
            print('retry synced', flush=True)
        elif operation == 'owner-loss':
            try:
                os.fsync(fd)
            except OSError as error:
                assert error.errno in disconnected
            else:
                raise AssertionError('owner-loss fsync replied success')
            print('disconnected', flush=True)
        elif operation == 'deadline':
            for _ in range(2):
                try:
                    os.fsync(fd)
                except OSError as error:
                    assert error.errno == errno.EIO
                else:
                    raise AssertionError('timed-out write replied success')
            print('failed twice', flush=True)
        elif operation == 'sync':
            os.fsync(fd)
            print('synced', flush=True)
        elif operation == 'read-eio':
            with mmap.mmap(-1, len(GUARD)) as block:
                try:
                    os.preadv(fd, [block], 0)
                except OSError as error:
                    assert error.errno == errno.EIO
                else:
                    raise AssertionError('corrupt first unit returned success')
            print('eio', flush=True)
        elif operation == 'rename':
            os.rename(path, path.with_name('renamed'))
            print('renamed', flush=True)
        else:
            with mmap.mmap(-1, len(GUARD)) as block:
                expected = SAME_MOUNT_GUARD[:len(GUARD)] if operation == 'read-peer' else GUARD
                assert os.preadv(fd, [block], 0) == len(GUARD) and block[:] == expected
            print('exact', flush=True)
    finally:
        try:
            os.close(fd)
        except OSError as error:
            if operation == 'read-fenced':
                assert error.errno == errno.EIO
                print('fenced close', flush=True)
            else:
                assert operation in ('owner-loss', 'read-loss', 'deadline') and error.errno in disconnected


if __name__ == '__main__':
    import sys
    if sys.argv[1:2] == ['actor']:
        actor(*sys.argv[2:])
        sys.exit(0)
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'provider', 'scratch'):
        parser.add_argument(arg, type=Path)
    parser.add_argument('width', type=int, choices=(1, 2))
    parser.add_argument('--owner-loss', action='store_true')
    parser.add_argument('--read-progress', action='store_true')
    parser.add_argument('--deadline', action='store_true')
    parser.add_argument('--interrupt', action='store_true')
    parser.add_argument('--host-read-provider', type=Path)
    parser.add_argument('--read-width', type=int, default=2, choices=(1, 2))
    parser.add_argument('--units', action='store_true')
    parser.add_argument('--unit-fault', action='store_true')
    parser.add_argument('--same-mount-reads', action='store_true')
    args = parser.parse_args()
    if args.unit_fault and not (args.units and args.read_width == 2 and args.width == 2
                               and not (args.owner_loss or args.deadline or args.interrupt)):
        parser.error('the corruption control requires --units, two workers per lane, and no other fault')
    if args.same_mount_reads and not (args.units and args.width == 2
                                       and not (args.owner_loss or args.deadline or args.interrupt or args.unit_fault)):
        parser.error('the same-mount row requires --units, two write workers, and no other fault')
    if args.units and not args.host_read_provider:
        parser.error('the first-unit row requires its provider probe')
    if args.host_read_provider and not args.read_progress:
        parser.error('the hosted read needs --read-progress')
    if args.interrupt and (not args.read_progress or args.owner_loss or args.width != 2):
        parser.error('the interrupt row uses two workers and --read-progress without --owner-loss')
    if args.deadline and not (args.owner_loss and args.read_progress):
        parser.error('the deadline row also requires --owner-loss and --read-progress')
    if args.owner_loss and args.width != 2:
        parser.error('the owner-loss row needs B to sync before A is released')
    scenario(args.cli.resolve(strict=True), args.provider.resolve(strict=True),
             args.scratch.resolve(strict=True), args.width, args.owner_loss, args.read_progress, args.deadline, args.interrupt,
             args.host_read_provider.resolve(strict=True) if args.host_read_provider else None, args.read_width, args.units, args.unit_fault,
             args.same_mount_reads)
