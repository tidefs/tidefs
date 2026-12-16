#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the shared host lanes through two disposable mounted Pool owners."""

import errno
import json
import mmap
import os
from pathlib import Path
import random
import secrets
from select import select
import signal
import subprocess as sp
import sys
import tempfile
import time


if sys.argv[1] == 'actor':
    fd = os.open(sys.argv[2], os.O_RDONLY | (os.O_DIRECT if sys.argv[3] == 'direct' else 0))
    size = 64 << 10 if 'slice' in sys.argv[4:] else 1 << 20
    with mmap.mmap(-1, size) as buffer:
        print('open', flush=True)
        assert sys.stdin.buffer.read(1) == b'g'
        try:
            size = os.preadv(fd, [buffer], 0)
        except OSError as error:
            if sys.argv[4:] != ['eio'] or error.errno != errno.EIO:
                raise
            sys.stdout.buffer.write(b'EIO')
        else:
            assert sys.argv[4:] != ['eio'], 'corrupt receipt served data'
            sys.stdout.buffer.write(buffer[:size])
    os.close(fd)
    raise SystemExit(0)


if sys.argv[1] == 'probe-writable-open':
    flags = os.O_RDWR | (os.O_TRUNC if sys.argv[3] == 'truncate' else 0)
    try:
        fd = os.open(sys.argv[2], flags)
    except OSError as err:
        print(f'open error {err.errno}', flush=True)
    else:
        print('open', flush=True)
        os.close(fd)
    raise SystemExit(0)


if sys.argv[1] == 'direct-writer':
    access = os.O_RDWR if 'read-write' in sys.argv[4:] else os.O_WRONLY
    fd = os.open(sys.argv[2], access | (0 if 'buffered' in sys.argv[4:] else os.O_DIRECT))
    print('open', flush=True)
    assert sys.stdin.buffer.read(1) == b'g'
    payload = Path(sys.argv[3]).read_bytes()
    if 'observe-refusal' in sys.argv[4:]:
        def cancel_write(_signum, _frame):
            raise InterruptedError(errno.EINTR, 'interrupt parked write')
        signal.signal(signal.SIGUSR1, cancel_write)
        signal.siginterrupt(signal.SIGUSR1, True)
    with mmap.mmap(-1, len(payload)) as buffer:
        buffer[:] = payload
        try:
            assert os.pwritev(fd, [buffer], 0) == len(payload)
        except OSError as err:
            if 'observe-refusal' not in sys.argv[4:]:
                raise
            print(f'error {err.errno}', flush=True)
            assert sys.stdin.buffer.read(1) == b'c'
            os.close(fd)
            raise SystemExit(0)
        print('write', flush=True)
        if 'before-sync' in sys.argv[4:]:
            assert sys.stdin.buffer.read(1) == b's'
        if 'sync-error' in sys.argv[4:]:
            for _ in range(2):
                try:
                    os.fsync(fd)
                except OSError as err:
                    assert err.errno == errno.EIO, err
                else:
                    raise AssertionError('failed selector acknowledged')
            print('sync error and fenced retry', flush=True)
            try:
                os.close(fd)
            except OSError as err:
                assert err.errno == errno.EIO, err
            raise SystemExit(0)
        os.fsync(fd)
        print('sync', flush=True)
    os.close(fd)
    raise SystemExit(0)


if sys.argv[1] == 'file-barrier':
    op = sys.argv[2]
    path = Path(sys.argv[3])
    class InterruptedBarrier(Exception):
        pass

    def cancel(_signum, _frame):
        raise InterruptedBarrier()

    signal.signal(signal.SIGUSR1, cancel)
    signal.siginterrupt(signal.SIGUSR1, True)
    fd = os.open(path, os.O_WRONLY)
    if len(sys.argv) > 4:
        data = Path(sys.argv[4]).read_bytes()
        assert os.pwrite(fd, data, 0) == len(data)
    print('open', flush=True)
    assert sys.stdin.buffer.read(1) == b'g'
    try:
        if op == 'fsync':
            os.fsync(fd)
        elif op in ('fdatasync', 'fdatasync-retry'):
            os.fdatasync(fd)
        else:
            assert op == 'close'
            os.close(fd)
            fd = -1
    except InterruptedBarrier:
        print('interrupted', flush=True)
        assert sys.stdin.buffer.read(1) == b'c'
        os.close(fd)
        raise SystemExit(0)
    except OSError as err:
        print(f'error {err.errno}', flush=True)
        if op == 'fdatasync-retry':
            assert sys.stdin.buffer.read(1) == b'g'
            try:
                os.fdatasync(fd)
            except OSError as retry:
                print(f'retry error {retry.errno}', flush=True)
            else:
                raise AssertionError('fenced fdatasync retry succeeded')
        assert sys.stdin.buffer.read(1) == b'c'
        if op != 'close':
            os.close(fd)
        raise SystemExit(0)
    print('barrier', flush=True)
    if fd >= 0:
        assert sys.stdin.buffer.read(1) == b'c'
        os.close(fd)
    raise SystemExit(0)


if sys.argv[1] == 'read-before-close':
    fd = os.open(sys.argv[2], os.O_RDONLY | os.O_DIRECT)
    with mmap.mmap(-1, int(sys.argv[3])) as buffer:
        n = os.preadv(fd, [buffer], 0)
        sys.stdout.buffer.write(buffer[:n])
        sys.stdout.buffer.flush()
    assert sys.stdin.buffer.read(1) == b'c'
    os.close(fd)
    raise SystemExit(0)


if sys.argv[1] == 'probe-preopened':
    fd = os.open(sys.argv[2], os.O_RDONLY | os.O_DIRECT)
    print('open', flush=True)
    assert sys.stdin.buffer.read(1) == b'g'
    with mmap.mmap(-1, 4096) as buffer:
        n = os.preadv(fd, [buffer], 0)
        print(f'read {n}', flush=True)
        sys.stdout.buffer.write(buffer[:n])
        sys.stdout.buffer.flush()
    assert sys.stdin.buffer.read(1) == b'c'
    os.close(fd)
    raise SystemExit(0)


if sys.argv[1] == 'probe-empty':
    fd = os.open(sys.argv[2], os.O_RDONLY | (os.O_DIRECT if sys.argv[3] == 'direct' else 0))
    print('open', flush=True)
    assert sys.stdin.buffer.read(1) == b'c'
    os.close(fd)
    raise SystemExit(0)


cli, service = (Path(arg).resolve(strict=True) for arg in sys.argv[1:3])
scenario = sys.argv[3] if len(sys.argv) > 3 else 'write'
assert scenario in ('read', 'serial-read-control', 'startup-refusal', 'write',
                    'mirror', 'mirror-serial-control', 'mirror-service-loss',
                    'receipt-read', 'receipt-control', 'receipt-corrupt',
                    'manifest-read', 'manifest-control', 'singleton-service-loss',
                    'receipt-overwrite', 'receipt-overwrite-control',
                    'read-owner-loss', 'read-single-worker',
                    'detached-file', 'detached-file-control', 'detached-file-cut', 'detached-file-child',
                    'detached-file-open', 'detached-file-truncate', 'detached-file-chmod',
                    'detached-file-receipt', 'detached-file-receipt-cut',
                    'detached-file-receipt-prefix-cut', 'detached-file-receipt-pair-cut',
                    'detached-file-receipt-manifest-cut', 'detached-file-receipt-manifest-all-cut',
                    'detached-file-receipt-manifest-hold', 'detached-file-receipt-manifest-hold-control',
                    'detached-file-receipt-barriers', 'detached-file-receipt-barriers-control',
                    'detached-file-receipt-barriers-cut', 'detached-file-receipt-barriers-child',
                    'detached-file-receipt-barriers-provider-loss',
                    'detached-file-receipt-input-budget-child',
                    'detached-file-receipt-saturation', 'detached-file-receipt-saturation-child',
                    'detached-file-receipt-saturation-cut', 'detached-file-receipt-saturation-control',
                    'detached-file-receipt-saturation-provider-loss',
                    'detached-file-frame', 'detached-file-frame-single',
                    'detached-file-node-credit', 'detached-file-node-credit-control',
                    'detached-file-frame-cross-pool', 'detached-file-frame-provider-loss',
                    'detached-file-frame-owner-loss', 'detached-file-frame-predecessor',
                    'detached-file-receipt-resumed-selector', 'detached-file-receipt-resumed-selector-control',
                    'detached-file-receipt-resumed-selector-data', 'detached-file-receipt-resumed-selector-data-control',
                    'detached-file-receipt-resumed-selector-data-loss',
                    'detached-file-receipt-resumed-selector-data-read',
                    'detached-file-receipt-resumed-selector-data-read-control',
                    'detached-file-mounted-selector-open', 'detached-file-mounted-selector-open-loss',
                    'detached-file-mounted-selector-queued', 'detached-file-mounted-selector-queued-loss',
                    'detached-file-mounted-selector-prepare-release',
                    'detached-file-mounted-selector-prepare-provider-loss',
                    'detached-file-mounted-selector-drain-release',
                    'detached-file-mounted-selector-drain-cut',
                    'detached-file-mounted-selector-drain-accepted-cut',
                    'detached-file-mounted-selector-drain-first-cut',
                    'detached-file-mounted-selector-drain-second-cut',
                    'detached-file-mounted-selector-drain-host-final-release',
                    'detached-file-mounted-selector-drain-host-final-cut',
                    'detached-file-mounted-selector-drain-host-final-provider-loss',
                    'detached-file-mounted-selector-drain-final-cut',
                    'detached-file-mounted-selector-drain-final-release',
                    'detached-file-mounted-selector-drain-provider-loss',
                    'detached-file-mounted-selector-prepare-cut',
                    'detached-file-mounted-selector-release', 'detached-file-mounted-selector-first-cut',
                    'detached-file-mounted-selector-second-cut', 'detached-file-mounted-selector-lose-first',
                    'detached-file-host-selector-release', 'detached-file-host-selector-first-cut',
                    'detached-file-host-selector-second-cut', 'detached-file-host-selector-lose-first',
                    'detached-file-selector-release', 'detached-file-selector-first-cut',
                    'detached-file-selector-second-cut',
                    'detached-file-buffered-body', 'detached-file-buffered-body-cut',
                    'detached-file-buffered-body-control',
                    'detached-file-receipt-buffered', 'detached-file-receipt-buffered-cut',
                    'detached-file-receipt-buffered-cross-pool', 'detached-file-receipt-buffered-control',
                    'detached-file-leaf', 'detached-file-leaf-control', 'detached-file-leaf-corrupt')
detached_file = scenario.startswith('detached-file')
mounted_selector = scenario.startswith('detached-file-mounted-selector')
dependency_drain = '-selector-drain-' in scenario
accepted_cut = scenario.endswith('-drain-accepted-cut')
host_final = '-drain-host-final-' in scenario
final_hold = '-drain-final-' in scenario or host_final
owner_hold = accepted_cut or (final_hold and not host_final)
drain_copy_cut = dependency_drain and scenario.endswith(('-first-cut', '-second-cut'))
drain_provider_hold = dependency_drain and not (final_hold or owner_hold or drain_copy_cut)
prepare_hold = '-selector-prepare-' in scenario
checkpoint_prepare = prepare_hold or dependency_drain
late_open = '-selector-open' in scenario or (checkpoint_prepare and not owner_hold)
queued_selector = '-selector-queued' in scenario or scenario.endswith('-selector-open-loss')
queued_loss = queued_selector and scenario.endswith('-loss')
prepare_loss = checkpoint_prepare and scenario.endswith('-provider-loss')
resumed_selector = scenario.startswith('detached-file-receipt-resumed-selector')
resumed_control = resumed_selector and scenario.endswith('-control')
resumed_data = resumed_selector and '-selector-data' in scenario
resumed_loss = resumed_data and scenario.endswith('-loss')
resumed_read = resumed_data and '-data-read' in scenario
host_selector = mounted_selector or scenario.startswith('detached-file-host-selector')
selector_loss = scenario.endswith('-selector-lose-first')
selector_hold = host_selector or scenario.startswith('detached-file-selector')
buffered_body = scenario.startswith('detached-file-buffered-body')
buffered = selector_hold or buffered_body or scenario.startswith('detached-file-receipt-buffered')
buffered_control = scenario == 'detached-file-receipt-buffered-control'
single_write_worker = scenario == 'detached-file-buffered-body-control'
buffered_cross_pool = buffered and scenario.endswith('-cross-pool')
leaf_receipt = scenario.startswith('detached-file-leaf')
leaf_control = scenario == 'detached-file-leaf-control'
leaf_corrupt = scenario == 'detached-file-leaf-corrupt'
node_credit = scenario.startswith('detached-file-node-credit')
node_control = node_credit and scenario.endswith('-control')
frame_compute = scenario.startswith('detached-file-frame') or node_credit
frame_cross_pool = scenario.endswith('-frame-cross-pool')
frame_single = scenario.endswith('-frame-single')
frame_provider_loss = scenario.endswith('-frame-provider-loss')
frame_owner_loss = scenario.endswith('-frame-owner-loss')
frame_predecessor = scenario.endswith('-frame-predecessor')
receipt_media_cut = {'detached-file-receipt-prefix-cut': 'prefix',
                     'detached-file-receipt-pair-cut': 'pair',
                     'detached-file-receipt-manifest-cut': 'manifest',
                     'detached-file-receipt-manifest-all-cut': 'all',
                     'detached-file-receipt-buffered-cut': 'all'}.get(scenario)
manifest_hold = scenario.startswith('detached-file-receipt-manifest-hold')
manifest_hold_control = scenario.endswith('-manifest-hold-control')
receipt_hold = scenario.startswith('detached-file-receipt')
input_budget = scenario == 'detached-file-receipt-input-budget-child'
body_saturation = scenario.startswith('detached-file-receipt-saturation') or input_budget
saturation_control = scenario == 'detached-file-receipt-saturation-control'
saturation_provider_loss = scenario == 'detached-file-receipt-saturation-provider-loss'
file_barriers = scenario.startswith('detached-file-receipt-barriers')
barriers_control = scenario == 'detached-file-receipt-barriers-control'
barriers_provider_loss = scenario == 'detached-file-receipt-barriers-provider-loss'
manifest_test = scenario.startswith('manifest-')
receipt_test = manifest_test or scenario.startswith('receipt-')
mirror = scenario.startswith('mirror')
overwrite = scenario.startswith('receipt-overwrite')
read_custody = scenario in ('read-owner-loss', 'read-single-worker')
runtime = Path('/run/tidefs')
assert os.geteuid() == 0
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', runtime, '-o', 'FSTYPE'],
                       text=True).strip() == 'tmpfs'
directory = runtime / 'foreground-io'
directory.mkdir(mode=0o700)
if node_credit and not node_control:
    slots = directory / 'body-slots'
    slots.mkdir(mode=0o700)
    for name, value in [('limit', b'1\n'), ('slot-0', b'')]:
        fd = os.open(slots / name, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
        os.write(fd, value)
        os.close(fd)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
env.pop('LD_PRELOAD', None)
guard = random.Random(37).randbytes(256 << 10)
if resumed_read:
    guard_tag = b'qa-exact-detached-read-during-selector-sync'
    guard = guard_tag + guard[len(guard_tag):]
payload = random.Random(91).randbytes(1 << 20)


def until(test, stopped=None):
    end = time.monotonic() + 20
    while time.monotonic() < end:
        if test():
            return
        if stopped and stopped.poll() is not None:
            raise AssertionError(f'process exited with {stopped.returncode}')
        time.sleep(.025)
    raise AssertionError('condition did not become ready')


def mounted(path):
    targets = sp.check_output(['findmnt', '-rn', '-o', 'TARGET'], text=True, timeout=5)
    return str(path) in targets.splitlines()


def stalled_receipt_offset(path, inode, manifest):
    # Locate the record carrying the first chunk of the known file. Its raw
    # object key is also embedded in the v3 placement receipt. Choose the most
    # recent exact key if an older staged copy survived on the file member.
    header, chunk_header = 96, 44
    with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        if manifest:
            starts = []
            for tag in (b'VFSCMAN1', b'VFSCMAN2'):
                at = media.find(tag)
                while at >= header:
                    if (media[at - header:at - header + 8] == b'VLOSREC1'
                            and int.from_bytes(media[at + 12:at + 20], 'little') == inode
                            and int.from_bytes(media[at + 28:at + 36], 'little') == len(payload)):
                        starts.append(at - header)
                    at = media.find(tag, at + len(tag))
            assert starts, 'the first file must have a persisted framed manifest'
            start = max(starts, key=lambda row: int.from_bytes(media[row + 16:row + 24], 'little'))
        else:
            data = media.find(payload[:64])
            start = data - chunk_header - header
            assert start >= 0 and media[start:start + 8] == b'VLOSREC1'
            assert media[start + header:start + header + 8] == b'VFSCHNK1'
        key = media[start + 56:start + 88]
        needle = b'TFSPRC3\0' + key
        pos = media.rfind(needle)
        assert pos >= header and media[pos - header:pos - header + 8] == b'VLOSREC1'
        return pos - header


class Pool:
    def __init__(self, base, mirrored=False):
        base.mkdir()
        self.name = 'qahio' + secrets.token_hex(4)
        self.member, self.mount, self.log = (base / x for x in ('member', 'mnt', 'log'))
        self.mount.mkdir()
        self.members = [self.member, base / 'replica'] if mirrored else [self.member]
        for member in self.members:
            with member.open('xb') as f:
                f.truncate(1 << 30)
        self.owner = None
        redundancy = ['--redundancy', 'replicated=2'] if mirrored else []
        self.ctl('create', self.name, '--file-devices', '--no-mount',
                 *redundancy, '--devices', *self.members)

    def ctl(self, *args):
        p = sp.run([cli, 'pool', *args], env=env, capture_output=True, timeout=30)
        assert p.returncode == 0, (args, p.stdout, p.stderr)

    def start(self, *flags, wait=True):
        mount_env = env.copy()
        if resumed_read:
            flags += ('-o', 'noatime')
            mount_env['TIDEFS_TEST_TRACE_READ_INGRESS'] = '1'
        if detached_file and scenario != 'detached-file-control' and not buffered_control and '--read-only' not in flags:
            mount_env['TIDEFS_TEST_DETACHED_FILE_WRITES'] = '1'
            mount_env['TIDEFS_FUSE_OP_DIAGNOSTICS'] = '1'
            if (file_barriers or body_saturation) and not barriers_control:
                mount_env['TIDEFS_TEST_DEFER_FILE_BARRIERS'] = '1'
        if selector_hold and self.member.parent.name == 'a' and '--read-only' not in flags:
            mount_env.update(LD_PRELOAD=str(shim), TIDEFS_TEST_STALL_SELECTOR_COPY=(
                '2' if scenario.endswith('-second-cut') else '1'),
                TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(ready),
                TIDEFS_TEST_STALL_RELEASE=str(gate), TIDEFS_TEST_STALL_MEMBER=str(self.member),
                TIDEFS_TEST_SELECTOR_INGRESS=str(row / 'selector-ingress'))
        if resumed_selector and '--read-only' not in flags:
            mount_env.update(LD_PRELOAD=str(shim), TIDEFS_TEST_SELECTOR_INGRESS=str(row / 'selector-ingress'),
                             TIDEFS_TEST_DEFER_FILE_BARRIERS='1', TIDEFS_TEST_DEFER_SELECTOR='1')
            mount_env.pop('TIDEFS_TEST_DEFER_DATA_SELECTOR', None)
            if resumed_data and not resumed_control:
                mount_env['TIDEFS_TEST_DEFER_DATA_SELECTOR'] = '1'
        if mounted_selector and self.member.parent.name == 'a' and '--read-only' not in flags:
            mount_env['TIDEFS_TEST_DEFER_SELECTOR'] = '1'
            if checkpoint_prepare:
                mount_env['TIDEFS_TEST_DEFER_CHECKPOINT_PREPARE'] = '1'
            if dependency_drain:
                mount_env['TIDEFS_TEST_DEFER_DEPENDENCY_DRAIN'] = '1'
            if accepted_cut:
                mount_env['TIDEFS_TEST_ACCEPTED_DRAIN_GATE'] = str(gate)
            if host_final:
                mount_env['TIDEFS_TEST_DEFER_FINAL_MEMBER_SYNC'] = '1'
            elif final_hold:
                mount_env.update(TIDEFS_TEST_FINAL_INODE_SYNC_GATE=str(gate),
                                 TIDEFS_TEST_TRACE_FILESYSTEM_TAIL='1')
        if host_selector:
            mount_env.pop('TIDEFS_TEST_STALL_SELECTOR_COPY', None)
        if input_budget:
            mount_env['TIDEFS_TEST_DETACHED_INPUT_SLOTS'] = '3'
        if detached_file:
            mount_env['TIDEFS_CONTENT_CHUNK_SIZE'] = '65536'
        with self.log.open('ab') as log:
            self.owner = sp.Popen([cli, 'pool', 'mount', self.name, self.mount,
                                   *flags, '--devices', *self.members],
                                  env=mount_env, stdout=log, stderr=log)
        if wait:
            until(lambda: mounted(self.mount), self.owner)

    def put(self, name, data):
        with (self.mount / name).open('xb') as f:
            assert f.write(data) == len(data)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(self.mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def read(self, name, direct=True):
        flags = ['iflag=direct'] if direct else []
        return sp.Popen(['dd', f'if={self.mount / name}', *flags, 'bs=1M', 'status=none'],
                        stdout=sp.PIPE)

    def exact(self):
        with self.read('guard') as reader:
            data, _ = reader.communicate(timeout=20)
            assert reader.returncode == 0 and data == guard

    def kill(self):
        self.owner.kill()
        assert self.owner.wait(timeout=10) == -signal.SIGKILL
        self.detach()

    def detach(self):
        if mounted(self.mount):
            sp.run(['umount', '--lazy', '--no-canonicalize', self.mount], check=True, timeout=10)

    def export(self):
        self.ctl('export', self.name)
        assert self.owner.wait(timeout=30) == 0

    def close(self):
        if self.owner and self.owner.poll() is None:
            self.kill()
        self.detach()


if scenario == 'startup-refusal':
    with tempfile.TemporaryDirectory(prefix='host-foreground-refusal-', dir='/var/tmp') as scratch:
        row = Path(scratch)
        member, mountpoint = row / 'member', row / 'mnt'
        mountpoint.mkdir()
        with member.open('xb') as f:
            f.truncate(1 << 30)
        name = 'qahio' + secrets.token_hex(4)
        sp.run([cli, 'pool', 'create', name, '--file-devices', '--no-mount',
                '--devices', member], env=env, check=True, timeout=30)
        # The administrator configured the service directory, but no service
        # has bound the sockets. Keep that state until the importer unwinds.
        command = [cli, 'pool', 'mount', name, mountpoint, '--devices', member]
        refusal = sp.run(command, env=env, text=True, capture_output=True, timeout=30)
        assert refusal.returncode != 0 and not mounted(mountpoint), refusal
        assert 'host foreground I/O' in refusal.stderr, refusal.stderr
        assert 'pool import unwound' in refusal.stderr, refusal.stderr
        worker = sp.Popen([service, directory, '2', '1'], env=env)
        owner = None
        try:
            until(lambda: (directory / 'write').exists() and (directory / 'read').exists(), worker)
            owner = sp.Popen(command, env=env)
            until(lambda: mounted(mountpoint), owner)
            with (mountpoint / 'after-refusal').open('xb') as f:
                f.write(guard)
                f.flush()
                os.fsync(f.fileno())
            assert (mountpoint / 'after-refusal').read_bytes() == guard
            sp.run([cli, 'pool', 'export', name], env=env, check=True, timeout=30)
            assert owner.wait(timeout=30) == 0
        finally:
            if owner and owner.poll() is None:
                owner.kill()
                owner.wait(timeout=10)
            if mounted(mountpoint):
                sp.run(['umount', '--lazy', '--no-canonicalize', mountpoint], check=True, timeout=10)
            worker.terminate()
            worker.wait(timeout=10)
    print('configured offline service refused; clean reimport and write passed')
    raise SystemExit(0)


with tempfile.TemporaryDirectory(prefix='host-foreground-io-', dir='/var/tmp') as scratch:
    row = Path(scratch)
    gate, arm, ready = (row / label for label in ('gate', 'arm', 'ready'))
    os.mkfifo(gate, 0o600)
    with os.fdopen(os.open(gate, os.O_RDWR | os.O_NONBLOCK), 'wb', buffering=0) as release:
        shim = row / 'hold.so'
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror',
                '-o', shim, Path(__file__).with_name('hold.c'), '-ldl'], check=True)
        expected = row / 'payload'
        expected.write_bytes(payload)
        service_env = dict(env, LD_PRELOAD=str(shim),
                           TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(ready),
                           TIDEFS_TEST_STALL_RELEASE=str(gate),
                           TIDEFS_TEST_STALL_MEMBER=str(row / 'a/member'),
                           TIDEFS_TEST_STALL_WORKER='tidefs-write-')
        if scenario in ('read', 'serial-read-control') or receipt_test or read_custody:
            service_env.update(TIDEFS_TEST_STALL_WORKER='tidefs-read-', TIDEFS_TEST_STALL_READ='1')
        selected_receipt = row / 'receipt-offset'
        if receipt_test:
            service_env.update(TIDEFS_TEST_STALL_RECEIPT=str(selected_receipt))
        sibling = row / 'sibling'
        if detached_file:
            tag = b'qa-held-mounted-body-apt2'
            held_payload = tag + payload[len(tag):65536]
            observe_tag = b'qa-independent-mounted-body-bpt2'
            other_payload = observe_tag + random.Random(657).randbytes(65536 - len(observe_tag))
            (row / 'held-data').write_bytes(held_payload)
            (row / 'other-data').write_bytes(other_payload)
            service_env.update(TIDEFS_TEST_STALL_WRITE_TAG=('TFSPRC3' if receipt_hold else tag.decode()),
                               TIDEFS_TEST_OBSERVE_WRITE_TAG=observe_tag.decode(),
                               TIDEFS_TEST_OBSERVE_WRITE_MEMBER=str(row / 'a/member'),
                               TIDEFS_TEST_OBSERVE_WRITE_DONE=str(sibling))
        body_reads = row / 'body-reads'
        if leaf_receipt:
            service_env.update(TIDEFS_TEST_STALL_WRITE_TAG='not-the-record-in-this-fixture',
                               TIDEFS_TEST_OBSERVE_WRITE_TAG=tag.decode(),
                               TIDEFS_TEST_OBSERVE_BODY_READS=str(body_reads))
        if frame_compute:
            service_env.update(TIDEFS_TEST_STALL_WORKER='tidefs-frame-',
                               TIDEFS_TEST_STALL_FRAME='1',
                               TIDEFS_TEST_STALL_MEMBER='/memfd:tidefs-frame-input (deleted)',
                               TIDEFS_TEST_OBSERVE_WRITE_MEMBER=str(row / ('b' if frame_cross_pool else 'a') / 'member'))
        if node_credit:
            service_env.pop('TIDEFS_TEST_STALL_FRAME')
            service_env.update(TIDEFS_TEST_STALL_WORKER='tidefs-write-',
                               TIDEFS_TEST_STALL_MEMBER=str(row / 'a/member'),
                               TIDEFS_TEST_OBSERVE_WRITE_MEMBER=str(row / 'b/member'))
        if buffered and not (buffered_body or selector_hold):
            service_env.update(TIDEFS_TEST_STALL_WRITE_TAG=(tag.decode() if buffered_control else 'TFSPRC3' if receipt_media_cut else 'VFSCMAN2'),
                               TIDEFS_TEST_OBSERVE_WRITE_MEMBER=str(row / ('b' if buffered_cross_pool else 'a') / 'member'))
        next_ready, next_gate = row / 'next-ready', row / 'next-gate'
        if queued_selector or resumed_selector:
            os.mkfifo(next_gate, 0o600)
            service_env.update(TIDEFS_TEST_STALL_NEXT_SELECTOR_READY=str(next_ready),
                               TIDEFS_TEST_STALL_NEXT_SELECTOR_RELEASE=str(next_gate))
        if resumed_selector:
            service_env.update(TIDEFS_TEST_STALL_SELECTOR_COPY='0', TIDEFS_TEST_STALL_NEXT_SELECTOR_COPY='1')
            if resumed_read:
                service_env.update(TIDEFS_TEST_STALL_SECOND_SELECTOR_SYNC='1',
                                   TIDEFS_TEST_OBSERVE_READ_TAG=guard_tag.decode(),
                                   TIDEFS_TEST_OBSERVE_READ_DONE=str(row / 'guard-member-read'))
        if host_selector:
            service_env.update(TIDEFS_TEST_STALL_WRITE_TAG='not-the-record-in-this-fixture',
                               TIDEFS_TEST_STALL_SELECTOR_COPY='2' if scenario.endswith('-second-cut') or selector_loss else '1')
            if selector_loss:
                service_env['TIDEFS_TEST_LOSE_FIRST_SELECTOR'] = '1'
        if checkpoint_prepare:
            service_env['TIDEFS_TEST_OBSERVE_SELECTOR_START'] = str(row / 'selector-start')
        if checkpoint_prepare and not drain_copy_cut:
            service_env.pop('TIDEFS_TEST_STALL_SELECTOR_COPY', None)
        if prepare_hold:
            service_env['TIDEFS_TEST_STALL_WRITE_TAG'] = 'TFSPOOL1'
        if drain_provider_hold or host_final:
            service_env['TIDEFS_TEST_STALL_MEMBER_SYNC'] = '1'
        if host_final:
            service_env['TIDEFS_TEST_STALL_SYNC_AFTER_SELECTOR'] = str(row / 'selector-start')
        if manifest_hold:
            service_env['TIDEFS_TEST_STALL_WRITE_TAG'] = 'VFSCMAN2'
        if receipt_media_cut:
            service_env['TIDEFS_TEST_RECEIPT_CUT'] = receipt_media_cut
        if mirror:
            service_env.update(TIDEFS_TEST_OBSERVE_WRITE_MEMBER=str(row / 'a/replica'),
                               TIDEFS_TEST_OBSERVE_WRITE_DONE=str(sibling))
        worker = sp.Popen([service, directory, '1' if scenario == 'read-single-worker' else '2',
                           '2' if (mirror or detached_file) and not single_write_worker else '1',
                           *(['1' if frame_single else '2'] if frame_compute else [])], env=service_env)
        pools = []
        writers = []
        try:
            until(lambda: (directory / 'write').exists() and (directory / 'read').exists(), worker)
            if frame_compute:
                until(lambda: (directory / 'frame').is_socket(), worker)
            for path in ([row / 'a'] if mirror or (detached_file and not (frame_cross_pool or buffered_cross_pool or node_credit or selector_hold)) else [row / 'a', row / 'b']):
                pool = Pool(path, mirrored=mirror)
                pools.append(pool)
                pool.start()
                pool.put('guard', guard)
            if detached_file:
                a = pools[0]
                child = scenario.endswith('-child')
                other_dir = (pools[1].mount if frame_cross_pool or buffered_cross_pool or node_credit else a.mount / 'child' if child else a.mount)
                if child:
                    result = sp.run([cli, 'dataset', 'create', 'filesystem', a.name + '/child'], env=env,
                                    capture_output=True, timeout=15)
                    assert result.returncode == 0, (result.stdout, result.stderr)
                    assert mounted(other_dir)
                first, other = a.mount / 'held', other_dir / 'other'
                parked_paths = [other_dir / f'queued-{i}' for i in range(3)] if body_saturation else []
                queued_path = a.mount / 'queued-barrier'
                for path in [first, other, *parked_paths, *([queued_path] if queued_selector else [])]:
                    path.touch(exist_ok=False)
                    fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
                    try:
                        os.fsync(fd)
                    finally:
                        os.close(fd)
                assert first.stat().st_size == 0
                with first.open('rb') as previous:
                    assert previous.read() == b''
                def direct_writer(path, payload, *flags):
                    handoff = ['before-sync'] if receipt_hold or frame_compute or leaf_receipt or single_write_worker or selector_hold else []
                    if buffered:
                        handoff.append('buffered')
                    proc = sp.Popen([sys.executable, __file__, 'direct-writer', path, payload, *handoff, *flags],
                                    stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
                    writers.append(proc)
                    assert select([proc.stdout], [], [], 5)[0] and proc.stdout.readline() == b'open\n'
                    return proc
                probes = []
                preopened = None
                if scenario.endswith('-open'):
                    preopened = sp.Popen([sys.executable, __file__, 'probe-preopened', first],
                                          stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
                    writers.append(preopened)
                    assert select([preopened.stdout], [], [], 5)[0]
                    assert preopened.stdout.readline() == b'open\n'
                barrier_rows = []
                extra_barriers = []
                if file_barriers:
                    (row / 'dirty-data').write_bytes(b'dirty before the receipt held\n')
                    # fsync on the same inode can serialize inside Linux
                    # before reaching FUSE. Use independent requests.
                    barrier_paths = [(other_dir if i % 2 == 0 else a.mount) / f'barrier-{i}'
                                     for i in range(10)]
                    for path in barrier_paths:
                        path.touch()
                    for directory_path in {path.parent for path in barrier_paths}:
                        fd = os.open(directory_path, os.O_RDONLY | os.O_DIRECTORY)
                        try:
                            os.fsync(fd)
                        finally:
                            os.close(fd)
                    for i, path in enumerate(barrier_paths):
                        op = ('fsync', 'fdatasync', 'close', 'fsync')[i] if i < 4 else 'fsync'
                        data = [row / 'dirty-data'] if i < 4 else []
                        proc = sp.Popen([sys.executable, __file__, 'file-barrier', op, path, *data],
                                        stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
                        writers.append(proc)
                        assert select([proc.stdout], [], [], 5)[0] and proc.stdout.readline() == b'open\n'
                        if i < 4:
                            barrier_rows.append((proc, path, op))
                        else:
                            extra_barriers.append(proc)
                held = direct_writer(first, row / 'held-data', *(['sync-error'] if selector_loss or prepare_loss else []))
                if leaf_receipt:
                    arm.touch()
                    held.stdin.write(b'g')
                    held.stdin.flush()
                    assert select([held.stdout], [], [], 6)[0] and held.stdout.readline() == b'write\n'
                    assert sibling.is_file()
                    count = lambda: len(body_reads.read_bytes()) if body_reads.exists() else 0
                    write_reads = count()
                    held.stdin.write(b's')
                    held.stdin.flush()
                    out, err = held.communicate(timeout=6)
                    assert held.returncode == 0 and out == b'sync\n', (out, err)
                    sync_reads = count()
                    a.export()
                    if leaf_control:
                        assert write_reads > 0, 'control did not reread the exact detached leaf'
                    else:
                        assert write_reads == sync_reads == 0, (write_reads, sync_reads)
                    a.start('--read-only')
                    a.exact()
                    reader = sp.run([sys.executable, __file__, 'actor', first, 'direct'],
                                    input=b'g', capture_output=True, timeout=6)
                    assert reader.returncode == 0 and reader.stdout == b'open\n' + held_payload
                    assert count() > sync_reads, 'strict read did not revisit the exact member leaf'
                    if leaf_corrupt:
                        start, _ = map(int, sibling.read_text().split())
                        with a.member.open('r+b', buffering=0) as member:
                            member.seek(start + 96 + 44)
                            member.write(bytes([held_payload[0] ^ 1]))
                            os.fsync(member.fileno())
                        reader = sp.run([sys.executable, __file__, 'actor', first, 'direct', 'eio'],
                                        input=b'g', capture_output=True, timeout=6)
                        assert reader.returncode == 0 and reader.stdout == b'open\nEIO', reader.stderr
                    a.export()
                    print(f'{scenario}: exact body rereads at WRITE={write_reads} and FSYNC={sync_reads}; verified reopen and strict read')
                    raise SystemExit(0)
                second = None if (resumed_selector or late_open) else direct_writer(other, row / 'other-data')
                parked_writers = []
                parked_payloads = []
                for i, path in enumerate(parked_paths):
                    tag = f'qa-detached-saturation-{i}-payload'.encode()
                    data = tag + random.Random(i + 701).randbytes(65536 - len(tag))
                    source = row / f'queued-data-{i}'
                    source.write_bytes(data)
                    parked_payloads.append(data)
                    if input_budget and i == 2:
                        parked_writers.append(None)  # Keep this file unopened for export.
                    else:
                        parked_writers.append(direct_writer(path, source, 'observe-refusal'))
                if resumed_selector:
                    dirty = b'already dirty before the detached receipt held the frontier\n'
                    dirty_source = row / 'dirty-data'
                    dirty_source.write_bytes(dirty)

                    def barrier(path, *data, op='fsync'):
                        proc = sp.Popen([sys.executable, __file__, 'file-barrier', op, path, *data],
                                        stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
                        writers.append(proc)
                        assert select([proc.stdout], [], [], 5)[0] and proc.stdout.readline() == b'open\n'
                        return proc

                    def choices():
                        with a.member.open('rb', buffering=0) as member:
                            return [os.pread(member.fileno(), 80, offset) for offset in (282624, 286720)]

                    def send(proc, byte=b'g'):
                        proc.stdin.write(byte)
                        proc.stdin.flush()

                    def arrived(proc, inode):
                        return f'{proc.pid} 20 {inode}' in (row / 'selector-ingress').read_text().splitlines()

                    def parks(inode):
                        return any('fuse file barrier parked' in line and f' ino={inode} ' in line
                                   for line in a.log.read_text().splitlines())

                    sync_op = 'fdatasync' if resumed_data else 'fsync'
                    waiter = barrier(other, dirty_source, op='fdatasync-retry' if resumed_loss else sync_op)
                    if resumed_read:
                        observer = sp.Popen([sys.executable, __file__, 'probe-preopened', a.mount / 'guard'],
                                            stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
                        writers.append(observer)
                        assert select([observer.stdout], [], [], 5)[0] and observer.stdout.readline() == b'open\n'
                    else:
                        observer = barrier(a.mount / 'guard')
                    waiting_inode, observer_inode = other.stat().st_ino, (a.mount / 'guard').stat().st_ino
                    before = choices()
                    arm.touch()
                    send(held)
                    until(lambda: ready.is_file() and ready.stat().st_size != 0, held)
                    send(waiter)
                    until(lambda: arrived(waiter, waiting_inode) and parks(waiting_inode), waiter)
                    assert not select([held.stdout, waiter.stdout], [], [], .15)[0] and choices() == before
                    with os.fdopen(os.open(next_gate, os.O_RDWR | os.O_NONBLOCK), 'wb', buffering=0) as next_release:
                        release.write(b'g')
                        until(lambda: next_ready.is_file() and next_ready.stat().st_size != 0, waiter)
                        at_hold = choices()
                        assert not select([waiter.stdout], [], [], .15)[0]
                        if resumed_read:
                            assert (int(next_ready.read_text().split()[0]) in (282624, 286720)
                                    and at_hold[0] == at_hold[1] != before[0]
                                    and int.from_bytes(at_hold[0][:8], 'little') == int.from_bytes(before[0][:8], 'little') + 1)
                        else:
                            assert at_hold == before
                        assert select([held.stdout], [], [], 5)[0] and held.stdout.readline() == b'write\n'
                        send(observer)
                        def exact_observer_read():
                            assert select([observer.stdout], [], [], 4)[0] and observer.stdout.readline() == b'read 4096\n'
                            data = bytearray()
                            while len(data) < 4096:
                                assert select([observer.stdout], [], [], 2)[0]
                                chunk = observer.stdout.read(4096 - len(data))
                                assert chunk
                                data.extend(chunk)
                            assert data == guard[:4096]

                        if resumed_read and not resumed_control:
                            until(lambda: f'exact selector parked ino={waiting_inode}' in a.log.read_text(), waiter)
                            exact_observer_read()
                            assert f'{observer.pid} 15 {observer_inode}' in (row / 'selector-ingress').read_text().splitlines()
                            assert (row / 'guard-member-read').exists(), 'no matching host READ member I/O'
                            print('exact same-mount direct read via host READ while second selector fdatasync held', flush=True)
                        elif resumed_control:
                            until(lambda: 'fuse_simple_request' in Path(f'/proc/{observer.pid}/stack').read_text(), observer)
                            assert not select([observer.stdout], [], [], .15)[0]
                            if resumed_read:
                                assert f'{observer.pid} 15 {observer_inode}' not in (row / 'selector-ingress').read_text().splitlines()
                            else:
                                assert not arrived(observer, observer_inode)
                            if resumed_read:
                                assert not (row / 'guard-member-read').exists()
                                print('control: same-mount direct read still in FUSE kernel', flush=True)
                        else:
                            until(lambda: f'exact selector parked ino={waiting_inode}' in a.log.read_text(), waiter)
                            until(lambda: arrived(observer, observer_inode) and parks(observer_inode), observer)
                            observer.send_signal(signal.SIGUSR1)
                            assert select([observer.stdout], [], [], 4)[0] and observer.stdout.readline() == b'interrupted\n'
                        assert choices() == at_hold and not select([waiter.stdout], [], [], .15)[0]
                        if resumed_loss:
                            worker.kill()
                            assert worker.wait(timeout=5) == -signal.SIGKILL
                            assert select([waiter.stdout], [], [], 5)[0] and waiter.stdout.readline() == b'error 5\n'
                            assert choices() == before
                            for endpoint in ('read', 'write'):
                                (directory / endpoint).unlink()
                            worker = sp.Popen([service, directory, '2', '2'], env=env)
                            until(lambda: (directory / 'write').is_socket() and (directory / 'read').is_socket(), worker)
                            send(waiter)
                            assert select([waiter.stdout], [], [], 5)[0] and waiter.stdout.readline() == b'retry error 5\n'
                            assert choices() == before
                            a.kill()
                            a.start('--read-only')
                            a.exact()
                            assert first.read_bytes() == other.read_bytes() == b''
                            a.export()
                            print(f'{scenario}: provider loss and same-owner retry returned EIO; cold reopen kept both predecessors', flush=True)
                            raise SystemExit(0)
                        next_release.write(b'g')
                        assert select([waiter.stdout], [], [], 5)[0] and waiter.stdout.readline() == b'barrier\n'
                        assert choices()[0] == choices()[1] != before[0]
                        assert int.from_bytes(choices()[0][:8], 'little') == int.from_bytes(before[0][:8], 'little') + 1
                        if resumed_read:
                            if resumed_control:
                                exact_observer_read()
                            send(observer, b'c')
                            assert observer.wait(timeout=5) == 0
                        elif resumed_control:
                            assert select([observer.stdout], [], [], 5)[0] and observer.stdout.readline() == b'barrier\n'
                        if resumed_data:
                            selected = choices()
                            clean = barrier(other, op=sync_op)
                            send(clean)
                            assert select([clean.stdout], [], [], 5)[0] and clean.stdout.readline() == b'barrier\n'
                            assert choices() == selected, 'clean data sync selected another receipt'
                        else:
                            for actor in (waiter, observer):
                                send(actor, b'c')
                                out, err = actor.communicate(timeout=6)
                                assert actor.returncode == 0 and not out, (out, err)
                            send(held, b's')
                            out, err = held.communicate(timeout=6)
                            assert held.returncode == 0 and out == b'sync\n', (out, err)
                    # Do not let export supply the successful fsync with a
                    # second durability barrier before the cold evidence.
                    a.kill()
                    a.start('--read-only')
                    a.exact()
                    assert first.read_bytes() == held_payload and other.read_bytes() == dirty
                    if resumed_read:
                        assert sorted(path.name for path in a.mount.iterdir()) == ['guard', 'held', 'other']
                        outcome = 'exact read ' + ('after release' if resumed_control else 'before release')
                    else:
                        outcome = 'no observer ingress' if resumed_control else 'observer dispatched and interrupted'
                    a.export()
                    print(f'{scenario}: queued dirty {sync_op} posted exact selector, {outcome} during hold, fresh open exact', flush=True)
                    raise SystemExit(0)
                if selector_hold:
                    peer = pools[1]
                    peer_path = peer.mount / 'peer'
                    peer_path.touch(exist_ok=False)
                    fd = os.open(peer.mount, os.O_RDONLY | os.O_DIRECTORY)
                    try:
                        os.fsync(fd)
                    finally:
                        os.close(fd)
                    peer_writer = direct_writer(peer_path, row / 'other-data')
                    def start_barrier(path):
                        proc = sp.Popen([sys.executable, __file__, 'file-barrier', 'fsync', path],
                                        stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
                        writers.append(proc)
                        assert select([proc.stdout], [], [], 5)[0] and proc.stdout.readline() == b'open\n'
                        return proc

                    if queued_selector:
                        # Linux serializes a WRITE and fsync on the same
                        # inode before the owner can see the fsync. Use a
                        # disjoint handle for the queued full barrier.
                        waiter = start_barrier(queued_path)
                        queued_inode = queued_path.stat().st_ino
                        if not queued_loss:
                            interrupted = start_barrier(a.mount / 'guard')
                            cancel_inode = (a.mount / 'guard').stat().st_ino
                    held.stdin.write(b'g')
                    held.stdin.flush()
                    assert select([held.stdout], [], [], 6)[0] and held.stdout.readline() == b'write\n'

                    def arrived(writer, opcode, inode):
                        return f'{writer.pid} {opcode} {inode}' in ingress.read_text().splitlines()

                    ingress = row / 'selector-ingress'
                    a_inode, b_inode = first.stat().st_ino, other.stat().st_ino
                    assert arrived(held, 16, a_inode)  # FUSE_WRITE

                    def choices():
                        with a.member.open('rb', buffering=0) as member:
                            return [os.pread(member.fileno(), 80, offset) for offset in (282624, 286720)]

                    def exact_usage(expected):
                        result = sp.run([cli, 'fs', 'get', 'all', a.name, '--json'], env=env,
                                        capture_output=True, timeout=10)
                        assert result.returncode == 0, (result.stdout, result.stderr)
                        values = {row['property']: row['value'] for row in json.loads(result.stdout)['items']}
                        keys = ('space.logical_used', 'space.accounted_physical', 'space.reserved')
                        assert [values[k] for k in keys] == [expected, expected, 0], (expected, {k: values.get(k) for k in keys})
                        print(f'cold CLI counters match {expected} allocated bytes and zero reservation', flush=True)

                    prior = choices()
                    assert prior[0] == prior[1] and any(prior[0])
                    log_start_at = a.log.stat().st_size
                    arm.touch()
                    if owner_hold:
                        gate.with_suffix('.arm').touch()
                    held.stdin.write(b's')
                    held.stdin.flush()
                    if accepted_cut:
                        until(lambda: 'exact dependency drain accepted before Store tail' in a.log.read_text(), held)
                        offset, width = (0, 0)
                    elif final_hold and not host_final:
                        until(lambda: f'final inode sync held ino={a_inode}' in a.log.read_text(), held)
                        offset, width = (0, 0)
                    else:
                        until(lambda: ready.is_file() and ready.stat().st_size != 0, held)
                        offset, width = map(int, ready.read_text().split())
                    assert arrived(held, 20, a_inode)  # FUSE_FSYNC
                    current = choices()
                    if final_hold:
                        assert (row / 'selector-start').exists()
                        assert current[0] == current[1] and current[0] != prior[0]
                        assert int.from_bytes(current[0][:8], 'little') == int.from_bytes(prior[0][:8], 'little') + 1
                        phases = a.log.read_bytes()[log_start_at:].decode()
                        assert 'dependency drain member barrier queued' in phases and 'raw checkpoint prepare queued' in phases
                        if host_final:
                            assert (offset, width) == (0, 0)
                            until(lambda: 'final inode member barrier queued' in a.log.read_bytes()[log_start_at:].decode(), held)
                        else:
                            assert 'tidefs-tail: selected frontier=' in phases
                        print('A has two successor selector copies but no final inode sync or reply', flush=True)
                    elif accepted_cut or drain_provider_hold:
                        assert (offset, width) == (0, 0) and current == prior
                        until(lambda: 'dependency drain member barrier queued' in a.log.read_text(), held)
                        assert not (row / 'selector-start').exists()
                    elif prepare_hold:
                        assert width > 80 and current == prior
                        until(lambda: f'raw checkpoint prepare queued offset={offset} len={width}' in a.log.read_text(), held)
                        assert not (row / 'selector-start').exists()
                    else:
                        assert offset in (282624, 286720) and width == 80
                        if drain_copy_cut:
                            log = a.log.read_text()
                            assert 'dependency drain member barrier queued' in log
                            assert 'raw checkpoint prepare queued' in log
                            assert (row / 'selector-start').exists()
                    slot = int(offset == 286720)
                    if not final_hold:
                        assert current[slot] == prior[slot]
                    changed = 2 if final_hold else int(scenario.endswith('-second-cut') or selector_loss)
                    assert sum(before != after for before, after in zip(prior, current)) == changed
                    if changed == 1:
                        old_generation = int.from_bytes(prior[slot][:8], 'little')
                        assert int.from_bytes(current[1 - slot][:8], 'little') == old_generation + 1
                    def check_open(path, mode, result):
                        probe = sp.run([sys.executable, __file__, 'probe-writable-open', path, mode],
                                       capture_output=True, timeout=5)
                        assert probe.returncode == 0 and probe.stdout == result, (probe.stdout, probe.stderr)

                    if late_open:
                        second = direct_writer(other, row / 'other-data', 'read-write')
                        # Reopen verifies the guard payload; a new strict raw
                        # read during the hold is a different carrier test.
                        check_open(a.mount / 'guard', 'truncate', b'open error 11\n')
                        assert (a.mount / 'guard').stat().st_size == len(guard)
                        assert choices() == current
                        print('new O_RDWR handle registered during selection; O_TRUNC refused with unchanged bytes', flush=True)
                    if not selector_loss:
                        second.stdin.write(b'g')
                        second.stdin.flush()
                        if mounted_selector and not owner_hold:
                            until(lambda: arrived(second, 16, b_inode), second)
                            try:
                                until(lambda: sibling.exists() and f'body stable before selector completion ino={b_inode}' in a.log.read_text(), second)
                            except AssertionError:
                                if second.poll() is not None:
                                    print('B result:', second.communicate(timeout=1), file=sys.stderr)
                                print('B media marker:', sibling.read_text() if sibling.exists() else 'absent', file=sys.stderr)
                                raise
                            body_offset, body_len = map(int, sibling.read_text().split())
                            with a.member.open('rb', buffering=0) as member:
                                assert other_payload in os.pread(member.fileno(), body_len, body_offset)
                            print('B reached /dev/fuse, completed its media barrier and readback, and parked before receipt', flush=True)
                        else:
                            stack = Path(f'/proc/{second.pid}/stack')
                            until(lambda: 'fuse_simple_request' in stack.read_text(), second)
                            print('B blocked in the kernel FUSE request:', stack.read_text().splitlines()[0], flush=True)
                    if queued_selector:
                        waiter.stdin.write(b'g')
                        waiter.stdin.flush()
                        parks = lambda ino: any('fuse file barrier parked' in line and f' ino={ino} ' in line
                                                for line in a.log.read_text().splitlines())
                        until(lambda: arrived(waiter, 20, queued_inode) and parks(queued_inode), waiter)
                        assert not select([waiter.stdout], [], [], .15)[0] and choices() == current
                    peer_writer.stdin.write(b'g')
                    peer_writer.stdin.flush()
                    assert select([peer_writer.stdout], [], [], 6)[0] and peer_writer.stdout.readline() == b'write\n'
                    peer_writer.stdin.write(b's')
                    peer_writer.stdin.flush()
                    out, err = peer_writer.communicate(timeout=6)
                    assert peer_writer.returncode == 0 and out == b'sync\n', (out, err)
                    assert not select([held.stdout, second.stdout], [], [], .6)[0]
                    if not mounted_selector or selector_loss or owner_hold:
                        assert not arrived(second, 16, b_inode), 'B reached the owner while A held the selector'
                        assert not sibling.exists(), 'B reached the member while A held the selector'
                    assert choices() == current
                    if prepare_hold or drain_provider_hold or accepted_cut:
                        assert not (row / 'selector-start').exists()
                    if final_hold and not host_final:
                        print('\n'.join(line for line in a.log.read_bytes()[log_start_at:].decode().splitlines()
                                        if 'tidefs-tail:' in line), flush=True)
                        # Allow B's eventual sync through the original path.
                        gate.with_suffix('.arm').unlink()
                    if prepare_loss:
                        worker.kill()
                        assert worker.wait(timeout=5) == -signal.SIGKILL
                        assert select([held.stdout], [], [], 5)[0]
                        assert held.stdout.readline() == b'sync error and fenced retry\n'
                        assert held.wait(timeout=5) == 0 and second.wait(timeout=5) != 0
                        check_open(other, 'ordinary', b'open error 5\n')
                        if host_final:
                            assert choices() == current and (row / 'selector-start').exists()
                        else:
                            assert choices() == prior and not (row / 'selector-start').exists()
                        a.kill()
                        peer.kill()
                        for lane in ('read', 'write'):
                            (directory / lane).unlink()
                        worker = sp.Popen([service, directory, '2', '2'], env=env)
                        until(lambda: all((directory / lane).is_socket() for lane in ('read', 'write')), worker)
                        a.start('--read-only')
                        a.exact()
                        assert first.read_bytes() == (held_payload if host_final else b'') and other.read_bytes() == b''
                        if host_final:
                            exact_usage(len(guard) + len(held_payload))
                        a.export()
                        peer.start('--read-only')
                        peer.exact()
                        assert peer_path.read_bytes() == other_payload
                        peer.export()
                        recovered = 'successor' if host_final else 'predecessor'
                        print(f'{scenario}: provider loss refused fsync and retry; {recovered} and peer reopened exactly', flush=True)
                        raise SystemExit(0)
                    if queued_loss:
                        worker.kill()
                        assert worker.wait(timeout=5) == -signal.SIGKILL
                        assert select([waiter.stdout], [], [], 5)[0] and waiter.stdout.readline() == b'error 5\n'
                        assert held.wait(timeout=5) != 0 and second.wait(timeout=5) != 0
                        if late_open:
                            check_open(other, 'ordinary', b'open error 5\n')
                            print('new O_RDWR open refused after provider loss', flush=True)
                        assert choices() == prior
                        a.kill()
                        peer.kill()
                        for lane in ('read', 'write'):
                            (directory / lane).unlink()
                        worker = sp.Popen([service, directory, '2', '2'], env=env)
                        until(lambda: all((directory / lane).is_socket() for lane in ('read', 'write')), worker)
                        a.start('--read-only')
                        a.exact()
                        assert all(path.read_bytes() == b'' for path in (first, other, queued_path))
                        print('queued fsync returned EIO after provider loss; neither unselected file replayed', flush=True)
                    elif queued_selector:
                        with os.fdopen(os.open(next_gate, os.O_RDWR | os.O_NONBLOCK), 'wb', buffering=0) as next_release:
                            release.write(b'g')
                            assert select([held.stdout], [], [], 5)[0] and held.stdout.readline() == b'sync\n'
                            assert select([second.stdout], [], [], 5)[0] and second.stdout.readline() == b'write\n'
                            assert select([waiter.stdout], [], [], 5)[0] and waiter.stdout.readline() == b'barrier\n'
                            selected_a = choices()
                            assert selected_a[0] == selected_a[1]
                            assert int.from_bytes(selected_a[0][:8], 'little') == int.from_bytes(prior[0][:8], 'little') + 1
                            second.stdin.write(b's')
                            second.stdin.flush()
                            until(lambda: next_ready.is_file() and next_ready.stat().st_size != 0, second)
                            until(lambda: f'exact selector parked ino={b_inode}' in a.log.read_text(), second)
                            assert choices() == selected_a and not select([second.stdout], [], [], .15)[0]

                            interrupted.stdin.write(b'g')
                            interrupted.stdin.flush()
                            until(lambda: arrived(interrupted, 20, cancel_inode) and parks(cancel_inode), interrupted)
                            interrupted.send_signal(signal.SIGUSR1)
                            assert select([interrupted.stdout], [], [], 4)[0]
                            assert interrupted.stdout.readline() == b'interrupted\n'
                            assert choices() == selected_a and not select([second.stdout], [], [], .15)[0]
                            next_release.write(b'g')
                            out, err = second.communicate(timeout=6)
                            assert second.returncode == 0 and out == b'sync\n', (out, err)
                            selected_b = choices()
                            assert selected_b[0] == selected_b[1]
                            assert int.from_bytes(selected_b[0][:8], 'little') == int.from_bytes(selected_a[0][:8], 'little') + 1
                            for proc in (interrupted, waiter):
                                proc.stdin.write(b'c')
                                proc.stdin.flush()
                                out, err = proc.communicate(timeout=6)
                                assert proc.returncode == 0 and not out, (out, err)
                            out, err = held.communicate(timeout=6)
                            assert held.returncode == 0 and not out, (out, err)
                        print('queued disjoint fsync resumed after A; another fsync was interrupted during B selection', flush=True)
                        a.export()
                        a.start('--read-only')
                        a.exact()
                        assert first.read_bytes() == held_payload and other.read_bytes() == other_payload
                    elif selector_loss:
                        release.write(b'g')
                        out, err = held.communicate(timeout=10)
                        assert held.returncode == 0 and out == b'sync error and fenced retry\n', (out, err)
                        damaged = choices()
                        assert damaged[1 - slot] == bytes(80) and damaged[slot] == current[1 - slot]
                        assert not sibling.exists()
                        a.kill()
                        a.start('--read-only')
                        a.exact()
                        assert first.read_bytes() == held_payload and other.read_bytes() == b''
                        print(f'{scenario}: exact successor from the surviving copy; sync and retry both failed', flush=True)
                    elif scenario.endswith('-cut'):
                        a.kill()
                        assert held.wait(timeout=5) != 0 and second.wait(timeout=5) != 0
                        if host_selector and not owner_hold:
                            log_start = a.log.stat().st_size
                            a.start('--read-only', wait=False)
                            assert a.owner.wait(timeout=5) != 0 and not mounted(a.mount)
                            assert 'still has delegated member I/O in flight' in a.log.read_bytes()[log_start:].decode()
                            assert choices() == current
                            worker.kill()
                            assert worker.wait(timeout=5) == -signal.SIGKILL
                            # Neither reopen nor peer operations below may
                            # submit through a new provider on a live owner.
                            peer.kill()
                            for lane in ('read', 'write'):
                                (directory / lane).unlink()
                            worker = sp.Popen([service, directory, '2', '2'], env=env)
                            until(lambda: all((directory / lane).is_socket() for lane in ('read', 'write')), worker)
                            print(f'{scenario}: takeover refused until the held provider died', flush=True)
                        a.start('--read-only')
                        a.exact()
                        assert first.read_bytes() == (held_payload if changed else b'')
                        assert other.read_bytes() == b''
                    else:
                        release.write(b'g')
                        out, err = held.communicate(timeout=10)
                        assert held.returncode == 0 and out == b'sync\n', (out, err)
                        if checkpoint_prepare:
                            assert (row / 'selector-start').exists()
                        if final_hold and not host_final:
                            assert arrived(second, 16, b_inode)
                            print(next(line for line in a.log.read_bytes()[log_start_at:].decode().splitlines()
                                       if f'after final inode sync ino={a_inode} ' in line), flush=True)
                        assert select([second.stdout], [], [], 6)[0] and second.stdout.readline() == b'write\n'
                        assert arrived(second, 16, b_inode) and sibling.exists()
                        second.stdin.write(b's')
                        second.stdin.flush()
                        out, err = second.communicate(timeout=10)
                        assert second.returncode == 0 and out == b'sync\n', (out, err)
                        if late_open:
                            a.kill()  # No export barrier supplies the fsync result.
                        else:
                            a.export()
                        a.start('--read-only')
                        a.exact()
                        assert first.read_bytes() == held_payload and other.read_bytes() == other_payload
                    if host_final:
                        exact_usage(len(guard) + len(held_payload) + (0 if scenario.endswith('-cut') else len(other_payload)))
                    a.export()
                    if owner_hold or not (queued_loss or (host_selector and scenario.endswith('-cut'))):
                        peer.export()
                    peer.start('--read-only')
                    peer.exact()
                    assert peer_path.read_bytes() == other_payload
                    peer.export()
                    actor = 'shared write worker in final inode sync' if host_final else 'mount owner before final inode sync' if final_hold else 'mount owner accepted dependency barrier before Store tail' if accepted_cut else ('shared write worker' if host_selector else 'mount owner')
                    progress = '' if selector_loss else ('B body stable without B reply; ' if mounted_selector and not owner_hold else
                        'no B FUSE ingress, member write or reply during hold; ')
                    print(f'{scenario}: {actor}, {changed} new selector copies during hold; {progress}'
                          'peer wrote and fsynced; both pools reopened exactly', flush=True)
                    raise SystemExit(0)
                if buffered_control:
                    # The normal buffered carrier acknowledges WRITE before
                    # materializing the buffer. Compare the member, not the
                    # user-visible WRITE latency, which has a different boundary.
                    held.stdin.write(b'g')
                    held.stdin.flush()
                    assert select([held.stdout], [], [], 6)[0] and held.stdout.readline() == b'write\n'
                    arm.touch()
                    held.stdin.write(b's')
                    held.stdin.flush()
                    until(lambda: ready.is_file() and ready.stat().st_size != 0, held)
                    second.stdin.write(b'g')
                    second.stdin.flush()
                    assert not select([held.stdout, second.stdout], [], [], .6)[0]
                    assert not sibling.exists(), 'synchronous materialization let B reach the member'
                    release.write(b'g')
                    out, err = held.communicate(timeout=10)
                    assert held.returncode == 0 and out == b'sync\n', (out, err)
                    assert select([second.stdout], [], [], 6)[0] and second.stdout.readline() == b'write\n'
                    second.stdin.write(b's')
                    second.stdin.flush()
                    out, err = second.communicate(timeout=10)
                    assert second.returncode == 0 and out == b'sync\n', (out, err)
                    assert sibling.is_file(), 'control did not resume B at the member'
                    a.export()
                    a.start('--read-only')
                    a.exact()
                    assert first.read_bytes() == held_payload and other.read_bytes() == other_payload
                    a.export()
                    print(f'{scenario}: ordinary WRITE buffered early, then owner-held FSYNC stopped B until release')
                    raise SystemExit(0)
                arm.touch()
                held.stdin.write(b'g')
                held.stdin.flush()
                until(lambda: ready.exists() and ready.stat().st_size != 0, held)
                if file_barriers:
                    barrier_clients = [proc for proc, _, _ in barrier_rows]
                    if not barriers_control:
                        barrier_clients += extra_barriers[:4]
                    for proc in barrier_clients:
                        proc.stdin.write(b'g')
                    if barriers_control:
                        # No semantic barrier reply may be mistaken for a timeout.
                        outcomes = {}
                        for proc, _, op in barrier_rows:
                            assert select([proc.stdout], [], [], 5)[0]
                            outcome = proc.stdout.readline()
                            assert outcome in (b'error 5\n', b'barrier\n'), (op, outcome)
                            outcomes.setdefault(op, []).append(outcome)
                        print(f'legacy results: {outcomes!r}')
                        assert any(b'error 5\n' in result for result in outcomes.values()), outcomes
                        a.kill()
                        release.write(b'g')
                        print(f'{scenario}: old dispatch reported EIO for busy file barriers')
                        raise SystemExit(0)
                    parked = lambda: a.log.read_bytes().count(b'fuse file barrier parked')
                    until(lambda: parked() == 8, held)
                    assert not select([p.stdout for p in barrier_clients], [], [], .08)[0]
                    barrier_overflow, replacement = extra_barriers[4:]
                    barrier_overflow.stdin.write(b'g')
                    assert select([barrier_overflow.stdout], [], [], 3)[0] and barrier_overflow.stdout.readline() == b'error 11\n'
                    interrupted = barrier_rows[-1][0]
                    interrupted.send_signal(signal.SIGUSR1)
                    assert select([interrupted.stdout], [], [], 3)[0] and interrupted.stdout.readline() == b'interrupted\n'
                    replacement.stdin.write(b'g')
                    until(lambda: parked() == 9, held)
                    barrier_clients = [p for p in barrier_clients if p != interrupted] + [replacement]
                second.stdin.write(b'g')
                second.stdin.flush()
                if node_credit:
                    b = pools[1]
                    def no_progress():
                        assert not select([second.stdout], [], [], .45)[0]
                        assert not sibling.exists(), 'another Pool reused the held node credit'
                    if not node_control:
                        no_progress()
                    else:
                        until(lambda: sibling.is_file() and sibling.stat().st_size != 0, second)
                    b.exact()
                    a.kill()
                    if not node_control:
                        no_progress()
                        attempt = os.open(slots / 'slot-0', os.O_RDONLY)
                        import fcntl
                        try:
                            try:
                                fcntl.flock(attempt, fcntl.LOCK_EX | fcntl.LOCK_NB)
                            except BlockingIOError:
                                pass
                            else:
                                raise AssertionError('provider did not keep the original credit after owner death')
                        finally:
                            os.close(attempt)
                    release.write(b'g')
                    until(lambda: sibling.is_file() and sibling.stat().st_size != 0, second)
                    assert select([second.stdout], [], [], 6)[0] and second.stdout.readline() == b'write\n'
                    second.stdin.write(b's')
                    second.stdin.flush()
                    out, err = second.communicate(timeout=10)
                    assert second.returncode == 0 and out == b'sync\n', (out, err)
                    b.export()
                    for pool in pools:
                        pool.start('--read-only')
                        pool.exact()
                    assert first.read_bytes() == b'' and other.read_bytes() == other_payload
                    for pool in pools:
                        pool.export()
                    print(f'{scenario}: exact recovery; predecessor and independent selected file')
                    raise SystemExit(0)
                if frame_compute:
                    assert tuple(map(int, ready.read_text().split())) == (0, len(held_payload) + 44)
                    reader = sp.run([sys.executable, __file__, 'actor', a.mount / 'guard', 'direct'],
                                    input=b'g', capture_output=True, timeout=4)
                    assert reader.returncode == 0 and reader.stdout == b'open\n' + guard, (reader.returncode, reader.stderr)
                    def finish_frame_writer(writer):
                        assert select([writer.stdout], [], [], 6)[0] and writer.stdout.readline() == b'write\n'
                        writer.stdin.write(b's')
                        writer.stdin.flush()
                        out, err = writer.communicate(timeout=6)
                        assert writer.returncode == 0 and out == b'sync\n', (out, err)

                    if frame_single:
                        assert not select([held.stdout, second.stdout], [], [], .6)[0]
                        assert not sibling.exists(), 'a single frame worker did not hold independent preparation'
                    else:
                        until(lambda: sibling.exists() and sibling.stat().st_size != 0, second)
                        finish_frame_writer(second)
                    assert first.stat().st_size == 0 and not select([held.stdout], [], [], .08)[0]
                    with a.member.open('rb') as member, mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_READ) as media:
                        assert media.find(held_payload[:64]) < 0, 'held frame reached media'
                    if frame_predecessor:
                        # SETXATTR can change the inode while Linux holds the
                        # direct-WRITE inode lock. Truncate/chmod may wait for it.
                        changed = sp.run([sys.executable, '-c',
                                          'import os,sys; os.setxattr(sys.argv[1], b"user.epoch", b"new predecessor")',
                                          first], capture_output=True, timeout=4)
                        assert changed.returncode == 0, changed.stderr
                        assert os.getxattr(first, b'user.epoch') == b'new predecessor'
                    if frame_provider_loss:
                        worker.kill()
                        assert worker.wait(timeout=10) == -signal.SIGKILL
                        assert held.wait(timeout=6) != 0
                        assert not held.stdout.read(), 'compute loss acknowledged an incomplete body'
                        a.kill()
                        for endpoint in ('read', 'write', 'frame'):
                            (directory / endpoint).unlink()
                        worker = sp.Popen([service, directory, '2', '2', '2'], env=env)
                        until(lambda: all((directory / lane).is_socket() for lane in ('read', 'write', 'frame')), worker)
                    elif frame_owner_loss:
                        a.kill()
                        assert held.wait(timeout=6) != 0 and not held.stdout.read()
                        # A frame worker has no import description: recover
                        # while that exact job is still blocked before reading.
                    else:
                        release.write(b'g')
                        if frame_single:
                            for writer in (held, second):
                                assert select([writer.stdout], [], [], 6)[0] and writer.stdout.readline() == b'write\n'
                            for writer in (held, second):
                                writer.stdin.write(b's')
                                writer.stdin.flush()
                                out, err = writer.communicate(timeout=6)
                                assert writer.returncode == 0 and out == b'sync\n', (out, err)
                        else:
                            finish_frame_writer(held)
                        for pool in pools:
                            pool.export()
                    for pool in pools:
                        pool.start('--read-only')
                        pool.exact()
                    assert first.read_bytes() == (b'' if frame_provider_loss or frame_owner_loss else held_payload)
                    if frame_predecessor:
                        assert os.getxattr(first, b'user.epoch') == b'new predecessor'
                    assert other.read_bytes() == other_payload
                    for pool in pools:
                        pool.export()
                    print(f'{scenario}: exact reopened bytes after held host frame preparation')
                    raise SystemExit(0)
                if buffered_cross_pool:
                    until(lambda: sibling.is_file() and sibling.stat().st_size != 0, second)
                    assert select([second.stdout], [], [], 6)[0] and second.stdout.readline() == b'write\n'
                    assert other.read_bytes() == other_payload and first.stat().st_size == 0
                    second.stdin.write(b's')
                    second.stdin.flush()
                    out, err = second.communicate(timeout=10)
                    assert second.returncode == 0 and out == b'sync\n', (out, err)
                    assert not select([held.stdout], [], [], .08)[0]
                    release.write(b'g')
                    assert select([held.stdout], [], [], 6)[0] and held.stdout.readline() == b'write\n'
                    assert first.read_bytes() == held_payload
                    held.stdin.write(b's')
                    held.stdin.flush()
                    out, err = held.communicate(timeout=10)
                    assert held.returncode == 0 and out == b'sync\n', (out, err)
                    for pool in pools:
                        pool.export()
                        pool.start('--read-only')
                        pool.exact()
                    assert first.read_bytes() == held_payload and other.read_bytes() == other_payload
                    for pool in pools:
                        pool.export()
                    print(f'{scenario}: second Pool synced ordinary buffered write while A manifest held')
                    raise SystemExit(0)
                if manifest_hold_control:
                    assert not select([held.stdout, second.stdout], [], [], .6)[0]
                    assert not sibling.exists(), 'old owner let B reach the member while A manifest was held'
                    release.write(b'g')
                    # Confirm this was a stalled old path, not a rejected write.
                    for writer in (held, second):
                        assert select([writer.stdout], [], [], 8)[0] and writer.stdout.readline() == b'write\n'
                    for writer in (held, second):
                        writer.stdin.write(b's')
                        writer.stdin.flush()
                        out, err = writer.communicate(timeout=10)
                        assert writer.returncode == 0 and out == b'sync\n', (out, err)
                    assert sibling.is_file(), 'control did not resume B at the member'
                    a.export()
                    a.start('--read-only')
                    a.exact()
                    assert first.read_bytes() == held_payload and other.read_bytes() == other_payload
                    a.export()
                    print(f'{scenario}: old manifest blocked B until release; both writes reopened exactly')
                    raise SystemExit(0)
                if receipt_hold:
                    until(lambda: sibling.exists() and sibling.stat().st_size != 0, second)
                    start, length = map(int, ready.read_text().split())
                    other_start, other_length = map(int, sibling.read_text().split())
                    assert length < 4096 and other_length >= len(other_payload)
                    assert start + length <= other_start or other_start + other_length <= start
                    assert not select([held.stdout, second.stdout], [], [], .1)[0], 'receipt wait acknowledged a write'
                    assert other.stat().st_size == 0 and first.stat().st_size == 0
                    live_queued, canceled, overflow = (parked_writers if body_saturation else (None, None, None))
                    if input_budget:
                        # Two live payloads on different datasets plus one
                        # parked input exhaust this Pool's three-chunk cap.
                        parked = live_queued
                        parked.stdin.write(b'g')
                        parked.stdin.flush()
                        count = lambda: a.log.read_bytes().count(b'fuse write parked')
                        until(lambda: count() == 1, parked)
                        canceled.stdin.write(b'g')
                        canceled.stdin.flush()
                        assert select([canceled.stdout], [], [], 4)[0]
                        assert canceled.stdout.readline() == b'error 11\n'
                        assert b'detached input byte limit refused len=65536' in a.log.read_bytes()
                        assert count() == 1
                        parked.send_signal(signal.SIGUSR1)
                        assert select([parked.stdout], [], [], 4)[0]
                        assert parked.stdout.readline() == b'error 4\n'
                        retry = direct_writer(parked_paths[1], row / 'queued-data-1')
                        retry.stdin.write(b'g')
                        retry.stdin.flush()
                        until(lambda: count() == 2, retry)
                        with a.member.open('rb') as member, mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_READ) as media:
                            assert all(media.find(data[:64]) < 0 for data in parked_payloads)
                        release.write(b'g')
                        for actor in [parked, canceled]:
                            actor.stdin.write(b'c')
                            actor.stdin.flush()
                            assert actor.communicate(timeout=6)[0] == b'' and actor.returncode == 0
                        for actor in [held, second, retry]:
                            assert select([actor.stdout], [], [], 8)[0] and actor.stdout.readline() == b'write\n'
                        for actor in [held, second, retry]:
                            actor.stdin.write(b's')
                            actor.stdin.flush()
                            out, err = actor.communicate(timeout=10)
                            assert actor.returncode == 0 and out == b'sync\n', (out, err)
                        a.export()
                        a.start('--read-only')
                        until(lambda: mounted(other_dir), a.owner)
                        a.exact()
                        assert first.read_bytes() == held_payload and other.read_bytes() == other_payload
                        assert [path.read_bytes() for path in parked_paths] == [b'', parked_payloads[1], b'']
                        a.export()
                        print(f'{scenario}: refused before copy, canceled parked input, retried and reopened exactly')
                        raise SystemExit(0)
                    if body_saturation:
                        def parked_count():
                            return a.log.read_bytes().count(b'fuse write parked')

                        live_queued.stdin.write(b'g')
                        live_queued.stdin.flush()
                        if saturation_control:
                            assert select([live_queued.stdout], [], [], 4)[0]
                            assert live_queued.stdout.readline() == b'error 5\n'
                            a.kill()
                            release.write(b'g')
                            print(f'{scenario}: third eligible writer returned EIO without a slot')
                            raise SystemExit(0)
                        until(lambda: parked_count() == 1, live_queued)
                        canceled.stdin.write(b'g')
                        canceled.stdin.flush()
                        until(lambda: parked_count() == 2, canceled)
                        overflow.stdin.write(b'g')
                        overflow.stdin.flush()
                        assert select([overflow.stdout], [], [], 4)[0]
                        assert overflow.stdout.readline() == b'error 11\n'
                        canceled.send_signal(signal.SIGUSR1)
                        assert select([canceled.stdout], [], [], 4)[0]
                        assert canceled.stdout.readline() == b'error 4\n'
                        assert all(path.stat().st_size == 0 for path in parked_paths)
                        with a.member.open('rb') as member, mmap.mmap(member.fileno(), 0, access=mmap.ACCESS_READ) as media:
                            assert all(media.find(data[:64]) < 0 for data in parked_payloads)
                    reader = sp.Popen([sys.executable, __file__, 'read-before-close', a.mount / 'guard', str(len(guard))],
                                      stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
                    writers.append(reader)
                    observed = bytearray()
                    deadline = time.monotonic() + 4
                    while len(observed) != len(guard):
                        assert select([reader.stdout], [], [], max(0, deadline - time.monotonic()))[0], 'guard read stalled'
                        piece = os.read(reader.stdout.fileno(), len(guard) - len(observed))
                        assert piece, 'guard read ended before returning the predecessor'
                        observed.extend(piece)
                    assert observed == guard
                    if file_barriers:
                        early = select([p.stdout for p in barrier_clients], [], [], .08)[0]
                        assert not early, [fd.readline() for fd in early]
                        assert (a.mount / 'guard').stat().st_size == len(guard)
                    if barriers_provider_loss or saturation_provider_loss:
                        worker.kill()
                        assert worker.wait(timeout=10) == -signal.SIGKILL
                        failed = [live_queued] if saturation_provider_loss else barrier_clients
                        for proc in failed:
                            assert select([proc.stdout], [], [], 5)[0]
                            assert proc.stdout.readline() == b'error 5\n'
                        assert held.wait(timeout=5) != 0 and second.wait(timeout=5) != 0
                        a.kill()
                        for endpoint in ('read', 'write'):
                            (directory / endpoint).unlink()
                        worker = sp.Popen([service, directory, '2', '2'], env=env)
                        until(lambda: (directory / 'write').exists() and (directory / 'read').exists(), worker)
                        a.start('--read-only')
                        a.exact()
                        assert first.read_bytes() == other.read_bytes() == b''
                        assert all(path.read_bytes() == b'' for path in parked_paths)
                        a.export()
                        print(f'{scenario}: provider loss refused parked barriers and preserved predecessors')
                        raise SystemExit(0)
                    if body_saturation:
                        assert not select([live_queued.stdout], [], [], .08)[0]
                    if scenario.endswith('-cut'):
                        a.kill()
                        assert held.wait(timeout=10) != 0 and second.wait(timeout=10) != 0
                        if body_saturation:
                            assert select([live_queued.stdout], [], [], 5)[0]
                            assert live_queued.stdout.readline().startswith(b'error '), 'owner loss acknowledged a waiting writer'
                        if file_barriers:
                            for proc in barrier_clients:
                                assert select([proc.stdout], [], [], 5)[0]
                                assert proc.stdout.readline().startswith(b'error '), 'owner loss acknowledged a barrier'
                        log_start = a.log.stat().st_size
                        a.start('--read-only', wait=False)
                        assert a.owner.wait(timeout=8) != 0 and not mounted(a.mount)
                        refusal = a.log.read_bytes()[log_start:].decode()
                        assert 'still has delegated member I/O in flight' in refusal, refusal
                        if receipt_media_cut:
                            with a.member.open('rb') as member:
                                member.seek(start)
                                prefix = member.read(length)
                                following = member.read(8)
                            assert prefix.startswith(b'VLOSREC1')
                            if receipt_media_cut == 'prefix':
                                assert b'TFSPRC3\0' not in prefix and following == bytes(8)
                            elif receipt_media_cut == 'pair':
                                assert prefix.count(b'TFSPRC3\0') == 1 and b'VFSCMAN2' not in prefix
                                assert prefix.endswith(bytes(96)) or following == bytes(8)
                            elif receipt_media_cut == 'manifest':
                                assert prefix.count(b'TFSPRC3\0') == 1 and b'VFSCMAN2' in prefix
                                assert following == bytes(8)
                            else:
                                assert prefix.count(b'TFSPRC3\0') == 2 and b'VFSCMAN2' in prefix
                                assert prefix.endswith(bytes(96))
                            worker.kill()
                            assert worker.wait(timeout=10) == -signal.SIGKILL
                            for endpoint in ('read', 'write'):
                                (directory / endpoint).unlink()
                            worker = sp.Popen([service, directory, '2', '2'], env=env)
                            until(lambda: (directory / 'write').exists() and (directory / 'read').exists(), worker)
                        else:
                            release.write(b'g')
                            time.sleep(.25)
                    else:
                        release.write(b'g')
                        if file_barriers:
                            for proc in (interrupted, barrier_overflow):
                                proc.stdin.write(b'c')
                            for proc in barrier_clients:
                                assert select([proc.stdout], [], [], 8)[0]
                                outcome = proc.stdout.readline()
                                assert outcome == b'barrier\n', (proc.args, outcome)
                                if proc != barrier_rows[2][0]:
                                    proc.stdin.write(b'c')
                                out, err = proc.communicate(timeout=6)
                                assert proc.returncode == 0 and not out, (out, err)
                        completed = [held, second]
                        if body_saturation:
                            completed.append(live_queued)
                            for writer in (canceled, overflow):
                                writer.stdin.write(b'c')
                                writer.stdin.flush()
                                out, err = writer.communicate(timeout=6)
                                assert writer.returncode == 0 and not out, (out, err)
                        for writer in completed:
                            assert select([writer.stdout], [], [], 8)[0] and writer.stdout.readline() == b'write\n'
                        if buffered:
                            # Read ordinary (cached) handles before either file
                            # sync. Replies must not expose stale EOF/pages.
                            assert first.read_bytes() == held_payload and other.read_bytes() == other_payload
                        for writer in completed:
                            writer.stdin.write(b's')
                            writer.stdin.flush()
                            out, err = writer.communicate(timeout=10)
                            assert writer.returncode == 0 and out == b'sync\n', (out, err)
                        if manifest_hold:
                            with a.member.open('rb') as member:
                                member.seek(start)
                                combined = member.read(length)
                            assert combined.count(b'TFSPRC3\0') == 2 and b'VFSCMAN2' in combined
                        reader.stdin.write(b'c')
                        reader.stdin.flush()
                        out, err = reader.communicate(timeout=5)
                        assert reader.returncode == 0, (out, err)
                        a.export()
                    a.start('--read-only')
                    if child:
                        until(lambda: mounted(other_dir), a.owner)
                    a.exact()
                    assert first.read_bytes() == (b'' if scenario.endswith('-cut') else held_payload)
                    assert other.read_bytes() == (b'' if scenario.endswith('-cut') else other_payload)
                    if file_barriers and not scenario.endswith('-cut'):
                        for _, path, op in barrier_rows[:2]:
                            assert path.read_bytes() == (row / 'dirty-data').read_bytes(), op
                    if body_saturation:
                        expected_third = b'' if scenario.endswith('-cut') else parked_payloads[0]
                        assert [path.read_bytes() for path in parked_paths] == [expected_third, b'', b'']
                    a.export()
                    print(f'{scenario}: body progress and predecessor reads while the receipt held the frontier')
                    raise SystemExit(0)
                if single_write_worker:
                    assert not select([held.stdout, second.stdout], [], [], 1.5)[0]
                    assert not sibling.exists(), 'one worker let B reach the member while A held'
                    assert held.poll() is None and second.poll() is None
                    release.write(b'g')
                    # Wait for both WRITE completions before testing the
                    # quiescent control; either fsync can race the other's
                    # live receipt frontier if submitted immediately here.
                    for writer in (held, second):
                        assert select([writer.stdout], [], [], 8)[0] and writer.stdout.readline() == b'write\n'
                    for writer in (second, held):
                        writer.stdin.write(b's')
                        writer.stdin.flush()
                        out, err = writer.communicate(timeout=10)
                        assert writer.returncode == 0 and out == b'sync\n', (out, err)
                    assert sibling.exists()
                    print(f'{scenario}: one write worker stopped B before member I/O; both completed after release',
                          flush=True)
                elif scenario.endswith('-control'):
                    try:
                        second.communicate(timeout=1.5)
                    except sp.TimeoutExpired:
                        pass
                    else:
                        raise AssertionError('serial control let B finish while A held')
                    assert not sibling.exists(), 'serial control let B reach the member'
                    assert held.poll() is None, 'control released the first worker early'
                    release.write(b'g')
                    for writer in (held, second):
                        out, err = writer.communicate(timeout=10)
                        assert writer.returncode == 0 and out == b'write\nsync\n', (out, err)
                else:
                    out, err = second.communicate(timeout=8)
                    assert second.returncode == 0 and out == b'write\nsync\n', (out, err)
                    assert held.poll() is None, 'A must still be held before its member write'
                    assert sibling.exists()
                    start, length = map(int, ready.read_text().split())
                    other_start, other_length = map(int, sibling.read_text().split())
                    assert start + length <= other_start or other_start + other_length <= start
                    assert other.read_bytes() == other_payload
                    assert first.stat().st_size == 0, 'unacknowledged body changed A size'
                    if buffered_body:
                        # B's application fsync has returned. Verify the same
                        # member carries B at its observed location and still
                        # does not carry A at the provider's blocked offset.
                        with a.member.open('rb', buffering=0) as member:
                            assert observe_tag in os.pread(member.fileno(), other_length, other_start)
                            assert tag not in os.pread(member.fileno(), length, start)
                        a.exact()
                        assert held.poll() is None, 'A escaped before B select and guard read'
                        assert not select([held.stdout], [], [], .08)[0], 'A replied before its body'
                        print(f'{scenario}: B fsynced a disjoint body on the same member; A and its WRITE reply still held',
                              flush=True)
                    if preopened:
                        preopened.stdin.write(b'g')
                        preopened.stdin.flush()
                        assert select([preopened.stdout], [], [], 3)[0], 'preopened read stalled'
                        assert preopened.stdout.readline() == b'read 0\n'
                        print('preopened read returned EOF before release', flush=True)
                        for mode in ('buffered', 'direct'):
                            probe = sp.Popen([sys.executable, __file__, 'probe-empty', first, mode],
                                            stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
                            writers.append(probe)
                            assert select([probe.stdout], [], [], 3)[0], f'{mode} open stalled'
                            assert probe.stdout.readline() == b'open\n', probe.communicate(timeout=1)
                            print(f'{mode} open returned before release', flush=True)
                            probes.append(probe)
                        probes.insert(0, preopened)
                        for probe in probes:
                            probe.stdin.write(b'c')
                            probe.stdin.flush()
                    if scenario.endswith('-truncate'):
                        probes = [sp.Popen(['truncate', '-s', str(len(held_payload) + 4096), first])]
                    if scenario.endswith('-chmod'):
                        probes = [sp.Popen(['chmod', '0640', first])]
                    if preopened is None:
                        writers.extend(probes)
                    for probe in probes:
                        deadline = time.monotonic() + 2
                        stack, channel = '', ''
                        while time.monotonic() < deadline and probe.poll() is None:
                            try:
                                stack = Path(f'/proc/{probe.pid}/stack').read_text()
                                channel = Path(f'/proc/{probe.pid}/wchan').read_text().strip()
                            except OSError:
                                continue
                            if channel in ('fuse_flush', 'do_truncate', 'chmod_common'):
                                break
                            time.sleep(.025)
                        print(f'held predecessor probe {probe.args!r}: status={probe.poll()} wchan={channel}\n{stack}',
                              flush=True)
                        assert probe.poll() is None and channel in ('fuse_flush', 'do_truncate', 'chmod_common'), stack
                    if scenario.endswith('-cut'):
                        a.kill()
                        assert held.wait(timeout=10) != 0
                        log_start = a.log.stat().st_size
                        a.start('--read-only', wait=False)
                        assert a.owner.wait(timeout=8) != 0 and not mounted(a.mount)
                        refusal = a.log.read_bytes()[log_start:].decode()
                        assert 'still has delegated member I/O in flight' in refusal, refusal
                        release.write(b'g')
                        if buffered_body:
                            # The provider may still install A after its
                            # owner dies. Require that installation before
                            # checking that recovery nevertheless ignores A.
                            with a.member.open('rb', buffering=0) as member:
                                until(lambda: tag in os.pread(member.fileno(), length, start), worker)
                        time.sleep(.25)
                    else:
                        release.write(b'g')
                        out, err = held.communicate(timeout=10)
                        assert held.returncode == 0 and out == b'write\nsync\n', (out, err)
                for probe in probes:
                    out, err = probe.communicate(timeout=4)
                    assert probe.returncode == 0, (out, err)
                if not scenario.endswith('-cut'):
                    a.export()
                a.start('--read-only')
                if child:
                    until(lambda: mounted(other_dir), a.owner)
                a.exact()
                assert other.read_bytes() == other_payload
                if scenario.endswith('-cut'):
                    assert first.read_bytes() == b''
                elif scenario.endswith('-truncate'):
                    assert first.read_bytes() == held_payload + bytes(4096)
                else:
                    assert first.read_bytes() == held_payload
                if scenario.endswith('-chmod'):
                    assert first.stat().st_mode & 0o777 == 0o640
                a.export()
                print(f'{scenario}: exact same-member write, sync and reopen boundary passed')
                raise SystemExit(0)
            if mirror:
                a = pools[0]
                arm.touch()
                writer = sp.Popen(['dd', f'if={expected}', f'of={a.mount / "two-copies"}',
                                   'bs=1M', 'conv=fsync', 'status=none'])
                writers.append(writer)
                until(ready.exists, writer)
                if scenario == 'mirror-serial-control':
                    time.sleep(.8)
                    assert not sibling.exists(), 'serial member control submitted both writes'
                else:
                    until(sibling.exists, writer)
                assert writer.poll() is None, 'sync acknowledged before both member writes'
                if scenario == 'mirror-service-loss':
                    worker.kill()
                    assert worker.wait(timeout=10) == -signal.SIGKILL
                    assert writer.wait(timeout=10) != 0
                    a.kill()
                    for endpoint in ('read', 'write'):
                        (directory / endpoint).unlink()
                    worker = sp.Popen([service, directory, '2', '2'], env=env)
                    until(lambda: (directory / 'write').exists() and (directory / 'read').exists(), worker)
                else:
                    release.write(b'g')
                    assert writer.wait(timeout=15) == 0
                    assert sibling.exists()
                    a.export()
                a.start('--read-only')
                a.exact()
                if scenario != 'mirror-service-loss':
                    assert (a.mount / 'two-copies').read_bytes() == payload
                a.export()
                print(f'{scenario}: member completion, publication boundary and exact reopen passed')
                raise SystemExit(0)
            if scenario == 'singleton-service-loss':
                a, b = pools
                arm.touch()
                writer = sp.Popen(['dd', f'if={expected}', f'of={a.mount / "cut"}',
                                   'bs=1M', 'conv=fsync', 'status=none'])
                writers.append(writer)
                until(ready.exists, writer)
                worker.kill()
                assert worker.wait(timeout=10) == -signal.SIGKILL
                assert writer.wait(timeout=10) != 0
                for endpoint in ('read', 'write'):
                    (directory / endpoint).unlink()
                worker = sp.Popen([service, directory, '2', '1'], env=env)
                until(lambda: (directory / 'write').exists() and (directory / 'read').exists(), worker)
                # Restarting workers alone must not rearm the same owner. A
                # different Pool did not delegate an uncertain write.
                assert a.owner.poll() is None
                retry = sp.run(['dd', f'if={expected}', f'of={a.mount / "retry"}',
                                'bs=1M', 'conv=fsync', 'status=none'], capture_output=True, timeout=12)
                assert retry.returncode != 0, retry.stderr
                b.put('healthy', payload)
                b.export()
                b.start('--read-only')
                assert (b.mount / 'healthy').read_bytes() == payload
                b.export()
                a.kill()
                a.start()
                a.exact()
                a.put('after-reopen', payload)
                a.export()
                a.start('--read-only')
                a.exact()
                assert (a.mount / 'after-reopen').read_bytes() == payload
                a.export()
                print('singleton-service-loss: intact peer, fenced live owner, exact durable reopen passed')
                raise SystemExit(0)
            a, b = pools
            if read_custody:
                for pool, data in ((a, payload), (b, payload[::-1])):
                    pool.put('cold', data)
                    pool.export()
                    pool.start('--read-only')
                for pool in (a, b):
                    child = sp.Popen([sys.executable, __file__, 'actor', pool.mount / 'cold', 'direct'],
                                     stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE)
                    writers.append(child)
                    assert select([child.stdout], [], [], 10)[0] and child.stdout.readline() == b'open\n'
                first, peer = writers
                arm.touch()
                first.stdin.write(b'g')
                first.stdin.flush()
                until(ready.exists, first)
                a.kill()
                assert first.wait(timeout=8) != 0 and not first.stdout.read()
                peer.stdin.write(b'g')
                peer.stdin.flush()
                if scenario == 'read-single-worker':
                    try:
                        peer.communicate(timeout=1)
                    except sp.TimeoutExpired:
                        pass
                    else:
                        raise AssertionError('the sole read worker was reused before backend release')
                else:
                    data, failure = peer.communicate(timeout=8)
                    assert peer.returncode == 0 and data == payload[::-1], failure
                release.write(b'g')
                data, failure = peer.communicate(timeout=12)
                assert peer.returncode == 0 and data == payload[::-1], failure
                a.start('--read-only')
                with a.read('cold') as reader:
                    data, _ = reader.communicate(timeout=12)
                    assert reader.returncode == 0 and data == payload
                a.exact()
                a.export()
                b.export()
                print(f'{scenario}: stopped owner, shared read capacity, and exact reopen passed')
                raise SystemExit(0)
            if scenario != 'write':
                # Separate files on the same ordinary RW mount. Reopen to avoid
                # both the adapter and the kernel satisfying the test from cache.
                a.put('first', payload)
                a.put('second', payload[::-1])
                inode = (a.mount / 'first').stat().st_ino
                a.export()
                if receipt_test:
                    position = stalled_receipt_offset(a.member, inode, manifest_test)
                    selected_receipt.write_text(str(position))
                a.start()
                first_options = ['eio'] if scenario == 'receipt-corrupt' else (['slice'] if overwrite else [])
                first = sp.Popen([sys.executable, __file__, 'actor', a.mount / 'first', 'direct',
                                  *first_options], stdin=sp.PIPE, stdout=sp.PIPE)
                second = sp.Popen([sys.executable, __file__, 'actor', a.mount / 'second', 'buffered'],
                                  stdin=sp.PIPE, stdout=sp.PIPE)
                writers.extend([first, second])
                for child in (first, second):
                    assert select([child.stdout], [], [], 10)[0] and child.stdout.readline() == b'open\n'
                arm.touch()
                first.stdin.write(b'g')
                first.stdin.flush()
                until(ready.exists, first)
                second.stdin.write(b'g')
                second.stdin.flush()
                if scenario in ('serial-read-control', 'receipt-control', 'manifest-control'):
                    try:
                        second.communicate(timeout=1)
                    except sp.TimeoutExpired:
                        pass
                    else:
                        raise AssertionError('serial control completed before release')
                else:
                    exact, _ = second.communicate(timeout=8)
                    assert second.returncode == 0 and exact == payload[::-1]
                assert first.poll() is None
                if overwrite:
                    # Direct reader has no cache page to hold across the
                    # write. Do not release the deferred chunk until the
                    # overlapping ordinary write has acknowledged.
                    replacement = payload[-(64 << 10):]
                    source = row / 'replacement'
                    source.write_bytes(replacement)
                    writer = sp.Popen(['dd', f'if={source}', f'of={a.mount / "first"}',
                                       'bs=64K', 'conv=notrunc,fsync', 'status=none'])
                    writers.append(writer)
                    assert writer.wait(timeout=8) == 0
                    assert first.poll() is None
                if scenario == 'receipt-corrupt':
                    # No production media: the worker is held before this
                    # exact pread on the fixture's temporary regular file.
                    fd = os.open(a.member, os.O_RDWR)
                    try:
                        at = position + 96 + 8
                        original = os.pread(fd, 1, at)
                        assert len(original) == 1
                        assert os.pwrite(fd, bytes([original[0] ^ 1]), at) == 1
                        os.fsync(fd)
                    finally:
                        os.close(fd)
                release.write(b'g')
                exact, _ = first.communicate(timeout=20)
                first_expected = payload
                if overwrite:
                    first_expected = (payload[:64 << 10] if scenario.endswith('-control') else replacement)
                if scenario == 'receipt-corrupt':
                    first_expected = b'EIO'
                assert first.returncode == 0 and exact == first_expected, (len(exact), len(first_expected))
                exact, _ = second.communicate(timeout=20)
                assert second.returncode == 0 and exact == payload[::-1]
                if scenario == 'receipt-corrupt':
                    a.kill()
                else:
                    a.export()
                b.export()
                if overwrite:
                    a.start('--read-only')
                    assert (a.mount / 'first').read_bytes() == replacement + payload[64 << 10:]
                    a.export()
                print(f'{scenario}: exact same-mount responses passed')
                raise SystemExit(0)
            arm.touch()
            writers.append(sp.Popen(['dd', f'if={expected}', f'of={a.mount / "cut"}',
                                     'bs=1M', 'conv=fsync', 'status=none']))
            until(ready.exists, writers[0])
            # The only host write worker is occupied by A. The independent
            # read pool must still serve B, and B's durable write must wait.
            b.exact()
            writers.append(sp.Popen(['dd', f'if={expected}', f'of={b.mount / "queued"}',
                                     'bs=1M', 'conv=fsync', 'status=none']))
            time.sleep(.25)
            assert writers[1].poll() is None
            a.kill()
            a.start('--read-only', wait=False)
            assert a.owner.wait(timeout=8) != 0 and not mounted(a.mount)
            assert writers[1].poll() is None
            release.write(b'g')
            assert writers[1].wait(timeout=20) == 0
            assert writers[0].wait(timeout=10) != 0
            a.start('--read-only')
            a.exact()
            a.export()
            b.export()
            b.start('--read-only')
            b.exact()
            assert (b.mount / 'queued').read_bytes() == payload
            b.export()
            print('cross-Pool write bound, independent read, dead-owner fence, and exact reopen passed')
        except Exception:
            for pool in pools:
                print(pool.log.read_text(), file=sys.stderr)
            raise
        finally:
            try:
                release.write(b'g')
            except OSError:
                pass
            for child in writers:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=10)
            for pool in pools:
                pool.close()
            worker.terminate()
            worker.wait(timeout=10)
