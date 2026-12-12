#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check real FUSE reads while an exact raw file request is held."""

import argparse
import ctypes
import errno
import hashlib
import mmap
import os
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path
from select import select

LENGTH = 128 << 10
OLD = hashlib.shake_256(b'held committed leaf').digest(LENGTH)
UPDATED = hashlib.shake_256(b'new committed leaf').digest(LENGTH)
UNIT_FILE = OLD + hashlib.shake_256(b'retained tail').digest((1 << 20) - LENGTH)
UNIT_PEER = hashlib.shake_256(b'other committed unit leaf').digest(1 << 20)


def until(check, process, timeout=3):
    end = time.monotonic() + timeout
    while not check():
        assert process.poll() is None and time.monotonic() < end, 'rendezvous timed out'
        time.sleep(.005)


def line(process, expected, timeout=3):
    assert select([process.stdout], [], [], timeout)[0], expected
    observed = process.stdout.readline().rstrip(b'\n')
    assert observed == expected, (expected, observed)


def step(process, byte):
    process.stdin.write(byte)
    process.stdin.flush()



REPEATED_READS = ('unit-published-truncate', 'unit-published-reclaim', 'unit-worker-output')

def read_actor(path, mode):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
    signal.signal(signal.SIGUSR1, lambda *_: None)
    signal.siginterrupt(signal.SIGUSR1, True)
    read = ctypes.CDLL(None, use_errno=True).pread
    read.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int64]
    read.restype = ctypes.c_ssize_t
    try:
        print('open', flush=True)
        with mmap.mmap(-1, LENGTH) as block:
            address = ctypes.addressof(ctypes.c_char.from_buffer(block))
            while (command := sys.stdin.buffer.read(1)) == b'g':
                size = read(fd, address, LENGTH, 0)
                if size < 0:
                    print(f'error {errno.errorcode[ctypes.get_errno()]}', flush=True)
                else:
                    print(f'data {size} {hashlib.sha256(block[:size]).hexdigest()}', flush=True)
                if mode not in REPEATED_READS:
                    break
            if mode in REPEATED_READS:
                assert command == b'x'
            if mode == 'interrupt':
                assert sys.stdin.buffer.read(1) == b'r'
                assert os.preadv(fd, [block], 0) == LENGTH and block[:] == OLD
                print('same handle read exact bytes', flush=True)
    finally:
        os.close(fd)


def read_again(path, mode):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
    try:
        print('open', flush=True)
        with mmap.mmap(-1, LENGTH) as block:
            while (command := sys.stdin.buffer.read(1)) == b'g':
                assert os.preadv(fd, [block], 0) == LENGTH and block[:] == OLD
                print('read exact bytes', flush=True)
            assert command == b'x'
    finally:
        os.close(fd)


def mutate_actor(path, mode):
    with open(path, 'r+b', buffering=0) as writer:
        print('open', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        if mode == 'overwrite':
            assert writer.write(UPDATED) == LENGTH
        else:
            writer.truncate(LENGTH // 2)
        if mode == 'unit-published-truncate':
            print('truncated', flush=True)
            assert sys.stdin.buffer.read(1) == b's'
        os.fsync(writer.fileno())
    print('synced', flush=True)


def sync_actor(path, _mode):
    with open(path, 'r+b', buffering=0) as writer:
        print('open', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        assert writer.write(OLD) == LENGTH
        os.fsync(writer.fileno())
    print('synced', flush=True)


def scenario(cli, probe, scratch, mode, append_probe, request_views, renew, mapped, admission_markers):
    assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    unit = mode.startswith('unit-')
    if unit:
        env.update(TIDEFS_EXPERIMENT_CONTENT_UNITS='1', TIDEFS_CONTENT_CHUNK_SIZE=str(1 << 20))
    with tempfile.TemporaryDirectory(prefix='read-lifetime-', dir=scratch) as root:
        root = Path(root)
        name = 'qaread' + secrets.token_hex(4)
        point = root / 'mount'
        member = root / 'member'
        runtime = root / 'io'
        held, release, released = [root / name for name in ('held', 'release', 'released')]
        maintenance = root / 'allow-maintenance'
        reclaim_release = root / 'release-reclaim'
        published_reclaim = mode == 'unit-published-reclaim'
        worker_output = mode == 'unit-worker-output'
        joining = mode == 'unit-join' or published_reclaim
        expiring_read = mode in ('unit-peer-deadline', 'unit-peer-interrupt')
        published_truncate = mode == 'unit-published-truncate'
        two = published_truncate or published_reclaim or expiring_read or mode in ('unit-one-worker', 'unit-two-workers', 'unit-saturation', 'unit-dual-loss')
        write_point, write_member, append_seen = [root / part for part in ('write-mount', 'write-member', 'append-seen')]
        write_name = 'qawrite' + secrets.token_hex(4)
        second = root / 'second'
        second_gate = root / 'second-gate'
        initial = UNIT_FILE if unit else OLD
        point.mkdir()
        runtime.mkdir(mode=0o700)
        os.mkfifo(release, 0o600)
        gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
        peer_gate = None
        if published_reclaim or expiring_read or mode in ('unit-saturation', 'unit-dual-loss'):
            os.mkfifo(second_gate, 0o600)
            peer_gate = os.open(second_gate, os.O_RDWR | os.O_NONBLOCK)
        with member.open('xb') as image:
            image.truncate(128 << 20)
        procs = []

        def ctl(*args):
            return sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=15, check=True)

        def mount(label, *, host=False, readonly=False, write=False):
            options = ['--read-only'] if readonly else []
            config = dict(env, TIDEFS_EXPERIMENT_HOST_FILE_READ=str(runtime)) if host else env
            if write and host:
                config = dict(config, TIDEFS_EXPERIMENT_HOST_APPEND_WRITE=str(runtime))
            if host and mapped:
                config['TIDEFS_EXPERIMENT_HOST_MAP_UNITS'] = '1'
            if unit and not readonly:
                config = dict(config, TIDEFS_QA_UNIT_MAINTENANCE=str(maintenance))
                if two or (host and request_views):
                    config['TIDEFS_EXPERIMENT_HOST_READ_WIDTH'] = '2'
                    if host and request_views:
                        config['TIDEFS_EXPERIMENT_HOST_REQUEST_VIEWS'] = request_views
                if published_truncate and host:
                    # No idle maintenance overlaps the isolated truncate.
                    config['TIDEFS_QA_REQUEST_OWNER_GATE'] = str(root / 'unused-owner-gate')
                    if renew:
                        config['TIDEFS_EXPERIMENT_HOST_RENEW_ON_TRUNCATE'] = '1'
                if two or mode in ('unit-join', 'unit-truncate'):
                    config['TIDEFS_EXPERIMENT_HOST_RECLAIM_JOIN'] = '1'
                if joining:
                    config['TIDEFS_QA_UNIT_RECLAIM_RELEASE'] = str(reclaim_release)
            pool, mountpoint, device = (write_name, write_point, write_member) if write else (name, point, member)
            with (root / f'{label}.log').open('xb') as log:
                owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mountpoint,
                                  '-o', 'noatime', *options, '--devices', device], env=config,
                                 stdout=log, stderr=sp.STDOUT)
            procs.append(owner)
            until(lambda: os.path.ismount(mountpoint), owner)
            until(lambda: sp.run([cli, 'pool', 'status', pool], env=env, stdout=sp.DEVNULL,
                                 stderr=sp.DEVNULL, timeout=2).returncode == 0, owner)
            return owner

        def unmount(owner, *, write=False):
            ctl('pool', 'export', write_name if write else name)
            assert owner.wait(timeout=8) == 0
            assert not os.path.ismount(write_point if write else point)

        def actor(verb, path):
            process = sp.Popen([sys.executable, __file__, verb, path, mode], env=env,
                               stdin=sp.PIPE, stdout=sp.PIPE, bufsize=0)
            procs.append(process)
            line(process, b'open')
            return process

        try:
            ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
            owner = mount('seed')
            with (point / 'file').open('xb', buffering=0) as writer:
                assert writer.write(initial) == len(initial)
                os.fsync(writer.fileno())
            if two:
                with (point / 'peer').open('xb', buffering=0) as writer:
                    assert writer.write(UNIT_PEER) == len(UNIT_PEER)
                    os.fsync(writer.fileno())
            unmount(owner)
            marks = dict(QA_READ_MEMBER=str(member), QA_READ_HELD=str(held), QA_READ_RELEASE=str(release),
                         QA_READ_RELEASED=str(released))
            if unit:
                marks['QA_READ_UNIT'] = '1'
            if two:
                marks['QA_READ_SECOND'] = str(second)
                if peer_gate is not None:
                    marks['QA_READ_SECOND_GATE'] = str(second_gate)
            width = '2' if published_truncate or published_reclaim or expiring_read or mode in ('unit-two-workers', 'unit-saturation', 'unit-dual-loss') else '1'
            argv = [sys.executable, probe, runtime] if worker_output else [probe, runtime, width]
            with (root / 'worker.log').open('xb') as log:
                worker = sp.Popen(argv, env=dict(env, **marks), stdout=log, stderr=sp.STDOUT)
            procs.append(worker)
            until((runtime / 'manifest-read').is_socket, worker)
            owner = mount('active', host=True)
            if append_probe:
                write_point.mkdir()
                with write_member.open('xb') as image:
                    image.truncate(128 << 20)
                ctl('pool', 'create', write_name, '--file-devices', '--no-mount', '--devices', write_member)
                write_owner = mount('write-seed', write=True)
                (write_point / 'payload').touch(exist_ok=False)
                unmount(write_owner, write=True)
                with (root / 'append.log').open('xb') as log:
                    append_worker = sp.Popen([append_probe, runtime, '1'], stdout=log, stderr=sp.STDOUT,
                                            env=dict(env, QA_APPEND_B=str(write_member), QA_APPEND_PEER=str(append_seen)))
                procs.append(append_worker)
                until((runtime / 'append-write').is_socket, append_worker)
                write_owner = mount('write-active', host=True, write=True)
                # Renew the writable import's receipt ceiling before the trial.
                with (write_point / 'warm').open('xb', buffering=0) as writer:
                    assert writer.write(b'warm') == 4
                    os.fsync(writer.fileno())
                assert not append_seen.exists()
                writer = actor('sync', write_point / 'payload')
            mutator = actor('mutate', point / 'file') if mode in ('overwrite', 'truncate', 'unit-truncate', 'unit-published-truncate') else None
            if published_reclaim or mode in ('unit-reclaim', 'unit-join'):
                with (point / 'obsolete').open('xb', buffering=0) as writer:
                    assert writer.write(b'x' * 4096) == 4096
                    os.fsync(writer.fileno())
                (point / 'obsolete').unlink()
                directory = os.open(point, os.O_DIRECTORY | os.O_RDONLY)
                try:
                    os.fsync(directory)
                finally:
                    os.close(directory)
            peer = actor('read', point / 'peer') if two else None
            read = actor('read', point / 'file')
            overflow = actor('read', point / 'file') if published_reclaim else None
            started = time.monotonic()
            if not worker_output:
                step(read, b'g')
                until(lambda: held.is_file() and held.stat().st_size != 0, read, timeout=1.5)
                assert not select([read.stdout], [], [], 0)[0]
            expected = initial
            if worker_output:
                faults = ('good', 'unsealed', 'length', 'digest', 'prefix', 'good')
                exact = f'data {LENGTH} {hashlib.sha256(OLD).hexdigest()}'.encode()
                for fault in faults:
                    (root / 'fault').write_text(fault)
                    step(read, b'g')
                    line(read, exact if fault == 'good' else b'error EIO')
                step(read, b'x')
                log = (root / 'worker.log').read_text().splitlines()
                assert tuple(row.split()[1] for row in log) == faults, log
                print(f'mapped={mapped}: refused unsealed, wrong length, digest, and prefix; exact recovery on same handle',
                      flush=True)
            elif expiring_read:
                if mode == 'unit-peer-interrupt':
                    until(lambda: Path(f'/proc/{read.pid}/wchan').read_text() in
                          ('request_wait_answer', 'fuse_simple_request'), read, timeout=.5)
                    read.send_signal(signal.SIGUSR1)
                    line(read, b'error EINTR', timeout=4)
                else:
                    line(read, b'error EIO', timeout=4)
                elapsed = time.monotonic() - started
                assert 1.8 < elapsed < 4, elapsed
                assert worker.poll() is None and not released.exists()
                if append_probe:
                    step(writer, b'g')
                    line(writer, b'synced')
                    assert writer.wait(timeout=2) == 0 and append_seen.is_file()
                    assert not released.exists()
                step(peer, b'g')
                until(lambda: second.is_file() and second.stat().st_size != 0, peer, timeout=1)
                overflow = actor('read', point / 'file')
                step(overflow, b'g')
                line(overflow, b'error EAGAIN', timeout=.5)
                assert overflow.wait(timeout=1) == 0 and not released.exists()
                os.write(peer_gate, b'g')
                line(peer, f'data {LENGTH} {hashlib.sha256(UNIT_PEER[:LENGTH]).hexdigest()}'.encode())
                assert peer.wait(timeout=2) == 0 and not released.exists()
                outcome = 'EIO' if append_probe else 'EINTR'
                print(f'read A returned {outcome} after {elapsed:.3f}s; its slot stayed charged while the peer read completed',
                      flush=True)
                if append_probe:
                    print('second-Pool append fsync completed while A stayed held', flush=True)
                os.write(gate, b'g')
                until(released.is_file, worker)
                held.unlink()
                second.unlink()
                retry_a = actor('read', point / 'file')
                retry_b = actor('read', point / 'peer')
                step(retry_a, b'g')
                until(lambda: held.is_file() and held.stat().st_size != 0, retry_a)
                step(retry_b, b'g')
                until(lambda: second.is_file() and second.stat().st_size != 0, retry_b, timeout=1)
                assert not select([retry_a.stdout, retry_b.stdout], [], [], 0)[0]
                os.write(peer_gate, b'g')
                os.write(gate, b'g')
                line(retry_a, f'data {LENGTH} {hashlib.sha256(OLD).hexdigest()}'.encode())
                line(retry_b, f'data {LENGTH} {hashlib.sha256(UNIT_PEER[:LENGTH]).hexdigest()}'.encode())
                assert retry_a.wait(timeout=2) == retry_b.wait(timeout=2) == 0
                print('both read slots accepted fresh held transfers after A drained', flush=True)
                if append_probe:
                    unmount(write_owner, write=True)
                    write_reopen = mount('write-reopen', readonly=True, write=True)
                    assert (write_point / 'payload').read_bytes() == OLD
                    assert (write_point / 'warm').read_bytes() == b'warm'
                    unmount(write_reopen, write=True)
                    print('write Pool reopened byte-exact', flush=True)
            elif published_reclaim:
                def events():
                    return [event.split() for event in (root / 'active.log').read_text().splitlines()
                            if event.startswith('QA_UNIT ')]

                step(peer, b'g')
                until(lambda: second.is_file() and second.stat().st_size != 0, peer, timeout=.5)
                original_frames = (held.read_text(), second.read_text())
                assert original_frames[0] != original_frames[1]
                first, other = [event[2:] for event in events() if event[1] == 'post']
                assert first[1] != other[1]
                maintenance.touch(exist_ok=False)
                until(lambda: len([row for row in events() if row[1:3] == ['join', 'reclaim']]) == 4,
                      owner, timeout=1.5)
                maintenance.unlink()
                os.write(gate, b'g')
                os.write(peer_gate, b'g')
                until(lambda: {row[2] for row in events() if row[1] == 'parked'} == {first[0], other[0]},
                      owner, timeout=.75)
                assert not select([read.stdout, peer.stdout], [], [], 0)[0]
                step(overflow, b'g')
                line(overflow, b'error EAGAIN', timeout=.5)
                step(overflow, b'x')
                assert not select([read.stdout, peer.stdout], [], [], 0)[0]
                reclaim_release.touch(exist_ok=False)
                first_reply, peer_reply = (f'data {LENGTH} {hashlib.sha256(data).hexdigest()}'.encode()
                                           for data in (OLD, UNIT_PEER[:LENGTH]))
                line(read, first_reply)
                line(peer, peer_reply)
                history = events()
                settled, = [idx for idx, row in enumerate(history)
                            if row[1:3] == ['reclaim', 'settled'] and int(row[3]) > 0]
                assert history[settled][4] == '0', history
                for identifier in (first[0], other[0]):
                    parked, = [i for i, row in enumerate(history) if row[1:] == ['parked', identifier, str(LENGTH)]]
                    reply, = [i for i, row in enumerate(history) if row[1:] == ['reply', identifier, 'current', str(LENGTH)]]
                    assert parked < settled < reply, history
                held.unlink()
                second.unlink()
                step(read, b'g')
                until(lambda: held.is_file() and held.stat().st_size != 0, read, timeout=.5)
                step(peer, b'g')
                until(lambda: second.is_file() and second.stat().st_size != 0, peer, timeout=.5)
                assert (held.read_text(), second.read_text()) == original_frames
                os.write(gate, b'g')
                os.write(peer_gate, b'g')
                line(read, first_reply)
                line(peer, peer_reply)
                posts = [event[2:] for event in events() if event[1] == 'post']
                assert len(posts) == 4 and [post[1:] for post in posts[2:]] == [first[1:], other[1:]], posts
                for row in history:
                    print(' '.join(row), flush=True)
                for process in (read, peer):
                    step(process, b'x')
                assert overflow.wait(timeout=2) == peer.wait(timeout=2) == 0
                print('both unchanged original handles reached the same worker frames after reclaim', flush=True)
            elif published_truncate:
                peer_reply = f'data {LENGTH} {hashlib.sha256(UNIT_PEER[:LENGTH]).hexdigest()}'.encode()
                first_inode = (point / 'file').stat().st_ino
                peer_inode = (point / 'peer').stat().st_ino
                step(peer, b'g')
                line(peer, peer_reply)
                assert second.is_file() and int(second.read_text()) != int(held.read_text())
                first_offset = held.read_text()
                peer_offset = second.read_text()
                assert not released.exists()
                step(mutator, b'g')
                line(mutator, b'truncated', timeout=1.5)
                assert mutator.poll() is None and not select([read.stdout], [], [], 0)[0]
                os.write(gate, b'g')
                line(read, b'error EAGAIN')
                held_at = held.stat().st_mtime_ns
                second.unlink()
                step(read, b'g')
                line(read, b'error EAGAIN', timeout=.5)
                step(peer, b'g')
                line(peer, peer_reply if renew else b'error EAGAIN', timeout=.75)
                assert held.stat().st_mtime_ns == held_at
                if renew:
                    assert second.is_file() and second.read_text() == peer_offset
                    second.unlink()
                else:
                    assert not second.exists()
                print(f'truncate before fsync: stale reply refused; old peer {"hosted" if renew else "refused"}; frame {first_offset}',
                      flush=True)
                step(mutator, b's')
                line(mutator, b'synced', timeout=1.5)
                assert mutator.wait(timeout=1) == 0
                if renew:
                    step(peer, b'g')
                    line(peer, peer_reply)
                    assert second.is_file() and second.read_text() == peer_offset
                    finish = (read, peer)
                else:
                    reopened_peer = actor('read', point / 'peer')
                    step(reopened_peer, b'g')
                    line(reopened_peer, peer_reply)
                    assert second.is_file() and second.read_text() == peer_offset
                    second.unlink()
                    step(peer, b'g')
                    line(peer, b'error EAGAIN', timeout=.5)
                    assert not second.exists()
                    finish = (read, peer, reopened_peer)
                for process in finish:
                    step(process, b'x')
                    assert process.wait(timeout=2) == 0
                expected = OLD[:LENGTH // 2]
                print('same peer handle stayed hosted after fsync' if renew else 'fresh open restored the unchanged hosted read',
                      flush=True)
            elif two:
                step(peer, b'g')
                peer_reply = f'data {LENGTH} {hashlib.sha256(UNIT_PEER[:LENGTH]).hexdigest()}'.encode()
                if width == '1':
                    assert not select([peer.stdout], [], [], .25)[0] and not second.exists()
                else:
                    until(lambda: second.is_file() and second.stat().st_size != 0, peer, timeout=1.5)
                    if peer_gate is None:
                        line(peer, peer_reply)
                    elif mode == 'unit-dual-loss':
                        assert not select([read.stdout, peer.stdout], [], [], 0)[0]
                        worker.kill()
                        assert worker.wait(timeout=2) == -signal.SIGKILL
                        line(read, b'error EIO')
                        line(peer, b'error EIO')
                        assert owner.poll() is None
                        print('both pending reads returned EIO after shared worker exit', flush=True)
                    else:
                        overflow = actor('read', point / 'file')
                        step(overflow, b'g')
                        line(overflow, b'error EAGAIN', timeout=.5)
                        assert overflow.wait(timeout=1) == 0
                        os.write(peer_gate, b'g')
                        line(peer, peer_reply)
                    if mode != 'unit-dual-loss':
                        assert not select([read.stdout], [], [], 0)[0]
                if mode != 'unit-dual-loss':
                    os.write(gate, b'g')
                    line(read, f'data {LENGTH} {hashlib.sha256(OLD).hexdigest()}'.encode())
                if width == '1':
                    line(peer, peer_reply)
                assert peer.wait(timeout=2) == 0 and second.is_file()
                assert int(second.read_text()) != int(held.read_text())
                print(f'{mode}: two exact worker offsets {held.read_text()} {second.read_text()}', flush=True)
            elif mutator:
                step(mutator, b'g')
                line(mutator, b'synced', timeout=1.5)
                assert mutator.wait(timeout=1) == 0
                assert not select([read.stdout], [], [], 0)[0]
                os.write(gate, b'g')
                line(read, b'error EAGAIN')
                expected = UPDATED if mode == 'overwrite' else OLD[:LENGTH // 2]
            elif mode in ('unit-idle', 'unit-reclaim', 'unit-join'):
                def seen(marker):
                    return marker in (root / 'active.log').read_text()

                if mode != 'unit-idle':
                    maintenance.touch(exist_ok=False)
                    transition = 'join' if joining else 'withdraw'
                    until(lambda: seen(f'QA_UNIT {transition} reclaim'), owner, timeout=1.5)
                    if not joining:
                        until(lambda: seen('QA_UNIT reclaim settled'), owner, timeout=1.5)
                os.write(gate, b'g')
                if joining:
                    until(lambda: seen('QA_UNIT parked'), owner, timeout=1)
                    assert not select([read.stdout], [], [], 0)[0]
                    reclaim_release.touch(exist_ok=False)
                line(read, b'error EAGAIN' if mode == 'unit-reclaim'
                     else f'data {LENGTH} {hashlib.sha256(OLD).hexdigest()}'.encode())
            elif mode == 'interrupt':
                until(lambda: Path(f'/proc/{read.pid}/wchan').read_text() in
                      ('request_wait_answer', 'fuse_simple_request'), read, timeout=.5)
                read.send_signal(signal.SIGUSR1)
                assert not select([read.stdout], [], [], .1)[0]
                # Allow both transfers; the retry must hit the same service.
                held.unlink()
                os.write(gate, b'gg')
                line(read, b'error EINTR')
                step(read, b'r')
                line(read, b'same handle read exact bytes')
                assert held.is_file()
            elif mode == 'worker-loss':
                worker.kill()
                assert worker.wait(timeout=2) == -signal.SIGKILL
                line(read, b'error EIO')
                assert owner.poll() is None
            elif mode == 'deadline':
                line(read, b'error EIO')
                assert worker.poll() is None and owner.poll() is None and not released.exists()
                retry = actor('retry', point / 'file')
                step(retry, b'g')
                line(retry, b'read exact bytes')
                assert not released.exists()
                held.unlink()
                os.write(gate, b'g' * 64)
                until(released.is_file, worker)
                # Normal FUSE traffic may win before collection. Remove the
                # held marker once, then wait for a new worker admission.
                end = time.monotonic() + 1.5
                while not held.exists():
                    assert time.monotonic() < end, 'read slot not rearmed'
                    step(retry, b'g')
                    line(retry, b'read exact bytes')
                step(retry, b'x')
                assert retry.wait(timeout=2) == 0
                print('deadline: verified another worker admission on the same live owner', flush=True)
            else:
                raise AssertionError(mode)
            assert read.wait(timeout=3) == 0
            if unit and not two and not worker_output:
                events = [row.split() for row in (root / 'active.log').read_text().splitlines()
                          if row.startswith('QA_UNIT ')]
                posts = [(i, row[2:]) for i, row in enumerate(events) if row[1] == 'post']
                assert len(posts) == 1, events
                start, (unique, inode, _) = posts[0]
                outcome = 'current' if mode in ('unit-idle', 'unit-join') else 'withdrawn'
                end, = [i for i, row in enumerate(events) if row[1:] == ['reply', unique, outcome, str(LENGTH)]]
                assert start < end
                changes = events[start + 1:end]
                if mode in ('unit-reclaim', 'unit-join'):
                    transition = 'join' if joining else 'withdraw'
                    changed, = [i for i, row in enumerate(changes) if row[1:4] == [transition, 'reclaim', inode]]
                    settled, = [i for i, row in enumerate(changes) if row[1:3] == ['reclaim', 'settled']]
                    assert int(changes[settled][3]) > 0 and changes[settled][4] == '0', events
                    assert changed < settled, events
                    if joining:
                        parked = next(i for i, row in enumerate(changes) if row[1:] == ['parked', unique, str(LENGTH)])
                        assert changed < parked < settled, events
                else:
                    assert not any(row[1:3] == ['withdraw', 'reclaim'] for row in changes), events
                for row in events[start:end + 1]:
                    print(' '.join(row), flush=True)
            assert (point / 'file').read_bytes() == expected
            unmount(owner)
            if published_truncate:
                events = [row for row in (root / 'active.log').read_text().splitlines() if row.startswith('QA_DIRECT ')]
                assert events.count(f'QA_DIRECT refuse withdrawn {first_inode}') == 1, events
                assert events.count(f'QA_DIRECT exact {peer_inode}') == (3 if renew else 2), events
                if admission_markers:
                    assert any(row.startswith('QA_DIRECT withdraw generic ') for row in events), events
                    refused = {int(row.split()[3]) for row in events
                               if row.startswith('QA_DIRECT refuse missing-binding ')}
                    assert refused == ({first_inode} if renew else {first_inode, peer_inode}), events
                    print('truncate: generic withdrawal and missing bindings identified', flush=True)
            reopened = mount('reopened', readonly=True)
            assert (point / 'file').read_bytes() == expected
            if two:
                assert (point / 'peer').read_bytes() == UNIT_PEER
            unmount(reopened)
            print(f'{mode}: exact live and reopened bytes', flush=True)
        except Exception:
            for log in sorted(root.glob('*.log')):
                print(f'{log.name}: {log.read_text()[-3000:]}', flush=True)
            raise
        finally:
            for process in reversed(procs):
                if process.poll() is None:
                    process.kill()
                    process.wait(timeout=5)
            os.close(gate)
            if peer_gate is not None:
                os.close(peer_gate)
            for path in (point, write_point):
                if path.exists() and sp.run(['findmnt', '-rn', '-M', path], stdout=sp.DEVNULL, timeout=3).returncode == 0:
                    sp.run(['umount', '--no-canonicalize', path], timeout=5, check=True)


if __name__ == '__main__':
    if len(sys.argv) == 4 and sys.argv[1] in ('read', 'mutate', 'retry', 'sync'):
        {'read': read_actor, 'mutate': mutate_actor, 'retry': read_again, 'sync': sync_actor}[sys.argv[1]](*sys.argv[2:])
    else:
        parser = argparse.ArgumentParser(description=__doc__)
        for arg in ('cli', 'probe', 'scratch'):
            parser.add_argument(arg, type=Path)
        parser.add_argument('mode', choices=('overwrite', 'truncate', 'interrupt', 'worker-loss', 'deadline',
                                             'unit-idle', 'unit-reclaim', 'unit-truncate', 'unit-join',
                                             'unit-one-worker', 'unit-two-workers', 'unit-saturation', 'unit-dual-loss',
                                             'unit-peer-deadline', 'unit-peer-interrupt', 'unit-published-truncate',
                                             'unit-published-reclaim', 'unit-worker-output'))
        parser.add_argument('--append-probe', type=Path)
        parser.add_argument('--request-views', nargs='?', const='1', choices=('1', 'published'))
        parser.add_argument('--renew', action='store_true')
        parser.add_argument('--mapped', action='store_true')
        parser.add_argument('--admission-markers', action='store_true')
        args = parser.parse_args()
        if args.renew and args.mode != 'unit-published-truncate':
            parser.error('renewal is scoped to the published truncate trial')
        if args.admission_markers and args.mode != 'unit-published-truncate':
            parser.error('admission-marker control requires the published truncate trial')
        if args.mode in REPEATED_READS and args.request_views != 'published':
            parser.error('the published trial requires published views')
        if args.request_views and not args.mode.startswith('unit-'):
            parser.error('request views require a first-unit fixture')
        if (args.mode == 'unit-peer-deadline') != bool(args.append_probe):
            parser.error('the peer deadline row requires its separate append probe')
        scenario(args.cli.resolve(strict=True), args.probe.resolve(strict=True),
                 args.scratch.resolve(strict=True), args.mode,
                 args.append_probe.resolve(strict=True) if args.append_probe else None, args.request_views, args.renew, args.mapped,
                 args.admission_markers)
