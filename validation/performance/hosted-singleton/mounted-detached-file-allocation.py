#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import struct
import subprocess as sp
import sys
import time
from select import select

if len(sys.argv) == 3 and sys.argv[1] in ('--read-actor', '--ready-read-actor'):
    fd = os.open(sys.argv[2], os.O_RDONLY | os.O_DIRECT)
    try:
        if sys.argv[1] == '--ready-read-actor':
            print('open', flush=True)
            assert sys.stdin.buffer.read(1) == b'g'
        with mmap.mmap(-1, 128 << 10) as data:
            try:
                count = os.preadv(fd, [data], 0)
                print(f'data {count} {hashlib.sha256(data[:count]).hexdigest()}', flush=True)
            except OSError as error:
                print(f'error {errno.errorcode[error.errno]}', flush=True)
    finally:
        os.close(fd)
    sys.exit(0)

if len(sys.argv) == 3 and sys.argv[1] == '--buffered-read-actor':
    fd = os.open(sys.argv[2], os.O_RDONLY)
    try:
        data = os.pread(fd, 128 << 10, 0)
        print(f'data {len(data)} {hashlib.sha256(data).hexdigest()}', flush=True)
    except OSError as error:
        print(f'error {errno.errorcode[error.errno]}', flush=True)
    finally:
        os.close(fd)
    sys.exit(0)

if len(sys.argv) == 3 and sys.argv[1] == '--write-timeout-actor':
    fd = os.open(sys.argv[2], os.O_RDWR)
    try:
        data = hashlib.shake_256(b'b').digest(128 << 10)
        assert os.write(fd, data) == len(data)
        print('written', flush=True)
        for _ in range(2):
            try:
                os.fsync(fd)
            except OSError as error:
                assert error.errno == errno.EIO, error
                print('error EIO', flush=True)
            else:
                raise AssertionError('unverified body was acknowledged')
    finally:
        try:
            os.close(fd)
        except OSError as error:
            assert error.errno == errno.EIO, error
    sys.exit(0)

if len(sys.argv) == 3 and sys.argv[1] == '--close-actor':
    fd = os.open(sys.argv[2], os.O_RDWR)
    data = hashlib.shake_256(b'close').digest(4096)
    assert os.write(fd, data) == len(data)
    print('written', flush=True)
    try:
        os.close(fd)
    except OSError as error:
        print(f'error {errno.errorcode[error.errno]}', flush=True)
        sys.exit(1)
    print('closed', flush=True)
    with open(sys.argv[2], 'rb', buffering=0) as f:
        os.fsync(f.fileno())
    print('synced', flush=True)
    sys.exit(0)

if len(sys.argv) == 3 and sys.argv[1] == '--write-actor':
    with open(sys.argv[2], 'r+b', buffering=0) as f:
        data = hashlib.shake_256(b'b').digest(128 << 10)
        assert f.write(data) == len(data)
        print('written', flush=True)
        try:
            os.fsync(f.fileno())
        except OSError as error:
            print(f'error {errno.errorcode[error.errno]}', flush=True)
            sys.exit(1)
        print('synced', flush=True)
    sys.exit(0)

if len(sys.argv) == 6 and sys.argv[1] == '--ingress-actor':
    import ctypes
    mode = sys.argv[4]
    disconnected = (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO)
    if mode == 'interrupt':
        import signal
        signal.signal(signal.SIGUSR1, lambda *_: None)
        signal.siginterrupt(signal.SIGUSR1, True)
    fd = os.open(sys.argv[2], os.O_RDWR)
    try:
        data = hashlib.shake_256(sys.argv[3].encode()).digest(int(sys.argv[5]))
        print('issued', flush=True)
        write = ctypes.CDLL(None, use_errno=True).write
        write.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_size_t]
        write.restype = ctypes.c_ssize_t
        count = write(fd, data, len(data))
        if count == -1:
            error = ctypes.get_errno()
            expected = {'owner-loss': disconnected, 'timeout': (errno.EIO,), 'interrupt': (errno.EINTR,), 'parent-cut': disconnected, 'parent-damage': (errno.EIO,)}
            assert error in expected.get(mode, ()), (mode, error)
            print(f'error {errno.errorcode[error]}', flush=True)
            sys.exit(1)
        assert count == len(data), count
        print('written', flush=True)
        os.fsync(fd)
        print('synced', flush=True)
    finally:
        try:
            os.close(fd)
        except OSError as error:
            assert mode in ('timeout', 'owner-loss', 'parent-cut', 'parent-damage') and error.errno in disconnected, error
    sys.exit(0)

parser = argparse.ArgumentParser(description="Exercise exact slot turnover on disposable FUSE media.")
parser.add_argument('cli', type=Path)
parser.add_argument('scratch', type=Path)
cases = parser.add_mutually_exclusive_group()
cases.add_argument('--cut', choices=['cut-first', 'cut-second'])
cases.add_argument('--scrub', action='store_true')
cases.add_argument('--held-read', choices=['stale', 'timeout', 'progress'])
cases.add_argument('--read-width', type=int, choices=[1, 2])
cases.add_argument('--held-write', choices=['success', 'owner-loss', 'timeout'])
cases.add_argument('--held-close', choices=['success', 'owner-loss', 'timeout'])
cases.add_argument('--fsync-contention', choices=['capture', 'post'])
parser.add_argument('--expect-prepost-busy', action='store_true')
parser.add_argument('--ingress-bytes', type=int, choices=(4095, 4096, 7631, 65536, 131072), default=131072)
parser.add_argument('--expect-ordinary-ingress', action='store_true')
cases.add_argument('--group-directory', action='store_true')
cases.add_argument('--write-ingress', choices=['width-one', 'success', 'success-cut', 'owner-loss', 'timeout', 'interrupt', 'interrupt-reuse', 'scrub', 'parent-cut', 'parent-damage'])
parser.add_argument('--paged-check', choices=['reuse-damage', 'cut-first', 'cut-second'],
                    help='verify physical allocation pages in the wide directory case')
parser.add_argument('--same-mount', action='store_true', help='run the read width case on one mount')
parser.add_argument('--buffered-read', action='store_true')
parser.add_argument('--provider', type=Path)
parser.add_argument('--shim', type=Path)
args = parser.parse_args()
if (args.cut or args.write_ingress in ('parent-cut', 'parent-damage')) and (not args.shim or not args.shim.is_absolute() or not args.shim.is_file()):
    parser.error('fault cases require an absolute --shim path to the interposer')
if (args.held_read or args.read_width or args.held_write or args.held_close or args.write_ingress) and not args.provider:
    parser.error('hosted cases require --provider')
if args.fsync_contention and args.provider is None:
    parser.error('--fsync-contention requires --provider')
if args.expect_ordinary_ingress and args.write_ingress != 'success':
    parser.error('--expect-ordinary-ingress requires --write-ingress success')
if args.expect_prepost_busy and not args.fsync_contention:
    parser.error('--expect-prepost-busy requires --fsync-contention')
if args.buffered_read and not (args.held_read or args.read_width):
    parser.error('--buffered-read requires a held-read or read-width case')
if args.held_read in ('stale', 'timeout') and args.buffered_read:
    parser.error('stale and timeout cases assert the direct-read syscall result')
if args.paged_check and not args.group_directory:
    parser.error('--paged-check requires --group-directory')
if args.paged_check in ('cut-first', 'cut-second'):
    if not args.shim or not args.shim.is_absolute() or not args.shim.is_file():
        parser.error('paged cut cases require an absolute --shim path')
    args.cut = args.paged_check
if args.same_mount and not args.read_width:
    parser.error('--same-mount requires --read-width')
read_actor = '--buffered-read-actor' if args.buffered_read else '--read-actor'
cli, scratch = args.cli.resolve(), args.scratch.resolve()
root = scratch / ('filesystem-' + secrets.token_hex(4))
root.mkdir()
point = root / 'mount'
point.mkdir()
member = root / 'member'
with member.open('xb') as f:
    f.truncate((512 if args.group_directory else 128) << 20)
name = 'qadetached' + secrets.token_hex(4)
env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
env.update(TIDEFS_CONTENT_CHUNK_SIZE=str(128 << 10), TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='14' * 32)
owner = None

def ctl(*args):
    p = sp.run([cli, *args], env=env, stdin=sp.DEVNULL, capture_output=True, timeout=15)
    if p.returncode:
        raise RuntimeError(f'{args}: {p.stderr.decode()}\n{p.stdout.decode(errors="replace")}')
    return p.stdout

def mounted():
    return any(s.split()[4] == str(point) for s in Path('/proc/self/mountinfo').read_text().splitlines())

def mount(phase, *options, inject=False, extra_env=None):
    global owner
    assert not mounted() and owner is None
    log = root / (phase + '.log')
    owner_env = dict(env, **(extra_env or {}))
    if inject:
        owner_env.update(LD_PRELOAD=str(args.shim), TIDEFS_SELECTOR_QA_MEMBER=str(member),
                         TIDEFS_SELECTOR_QA_ARM=str(root / 'arm'), TIDEFS_SELECTOR_QA_MODE=args.cut)
    with log.open('xb') as out:
        owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                          '-o', 'noatime', *options, '--devices', member], env=owner_env,
                         stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
    end = time.monotonic() + 15
    while owner.poll() is None and time.monotonic() < end:
        if mounted():
            try:
                ctl('pool', 'status', name)
            except RuntimeError as err:
                if 'live Pool owner busy or unavailable' not in str(err):
                    raise
                time.sleep(.025)
                continue
            print('mounted', phase, 'pid', owner.pid, Path(f'/proc/{owner.pid}/cmdline').read_bytes().split(b'\0')[0], flush=True)
            return
        time.sleep(.025)
    raise AssertionError(log.read_text())

def export():
    global owner
    ctl('pool', 'export', name)
    assert owner.wait(timeout=12) == 0 and not mounted()
    owner = None

def write(path, data):
    with (point / path).open('wb') as f:
        assert f.write(data) == len(data)
        f.flush()
        os.fsync(f.fileno())

def locations(data):
    # The body frame has no append-window epoch. Match the entire 128 KiB
    # payload, not a filename/length or an offset printed by the writer.
    candidates = []
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
        offset = 0
        while (at := media.find(data, offset)) >= 0:
            offset = at + len(data)
            start = at - 44 - 96
            header = media[start:start + 96]
            if header.startswith(b'VLOSREC1') and media[at-44:at-36] == b'VFSCHNK1':
                birth, length = struct.unpack_from('<QQ', header, 16)
                epoch = struct.unpack_from('<Q', header, 88)[0]
                if epoch == 0 and length == 44 + len(data):
                    candidates.append((start, birth))
    return candidates

def scrub(*command, clean):
    p = sp.run([cli, *command, '--json'], env=env, stdin=sp.DEVNULL,
               capture_output=True, timeout=15)
    report = json.loads(p.stdout)
    assert p.returncode == (0 if clean else 1), (report, p.stderr)
    assert report['pass'] == clean and report['state_source'] == 'live-owner', report
    assert report['repair_attempted'] is False, report
    print('scrub', command, report, flush=True)
    return report


def corrupt_and_restore(record, check):
    # Damage one byte in the body, not the selector, parent or sibling.
    offset = record + 96 + 44 + 17
    with member.open('r+b', buffering=0) as f:
        original = os.pread(f.fileno(), 1, offset)
        assert len(original) == 1
        assert os.pwrite(f.fileno(), bytes([original[0] ^ 1]), offset) == 1
        os.fsync(f.fileno())
        try:
            check()
        finally:
            assert os.pwrite(f.fileno(), original, offset) == 1
            os.fsync(f.fileno())


def hosted_read_width(first, A, B):
    runtime = root / 'host'
    held, ready_peer, release = (root / mark for mark in ('held', 'peer', 'release'))
    point_b = point if args.same_mount else root / 'mount-peer'
    right_path = point_b / ('other' if args.same_mount else 'file')
    member_b = root / 'member-peer'
    name_b = name + 'b'
    if not args.same_mount:
        point_b.mkdir()
    runtime.mkdir(mode=0o700)
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    worker = peer_owner = left = right = None
    if not args.same_mount:
        with member_b.open('xb') as f:
            f.truncate(128 << 20)

    def until(check, process, timeout):
        deadline = time.monotonic() + timeout
        while not check():
            assert process.poll() is None and time.monotonic() < deadline, 'cross-Pool rendezvous timed out'
            time.sleep(.005)

    def read_at(path):
        return sp.Popen([sys.executable, __file__, read_actor, path], stdout=sp.PIPE, stderr=sp.PIPE)

    def exact(process, payload):
        out, err = process.communicate(timeout=3)
        assert process.returncode == 0 and out.strip() == f'data {len(payload)} {hashlib.sha256(payload).hexdigest()}'.encode(), (out, err)

    try:
        if args.same_mount:
            write('other', B)
            [(b_offset, _)] = locations(B)
            assert b_offset != first[0]
        export()
        if not args.same_mount:
            ctl('pool', 'create', name_b, '--file-devices', '--no-mount', '--devices', member_b)
        marks = dict(QA_READ_MEMBER=str(member), QA_READ_HELD=str(held), QA_READ_RELEASE=str(release),
                     QA_READ_PEER_MEMBER=str(member_b), QA_READ_PEER=str(ready_peer))
        if args.same_mount:
            marks['QA_READ_OFFSET'] = str(first[0])
        with (root / 'provider.log').open('xb') as log:
            worker = sp.Popen([args.provider.resolve(strict=True), runtime, str(args.read_width)],
                              env=dict(env, **marks), stdout=log, stderr=sp.STDOUT)
        until((runtime / 'manifest-read').is_socket, worker, 3)
        env['TIDEFS_EXPERIMENT_HOST_FILE_READ'] = str(runtime)
        mount('width-primary')
        if not args.same_mount:
            with (root / 'width-peer.log').open('xb') as log:
                peer_owner = sp.Popen([cli, 'pool', 'import', name_b, '--foreground', '--mountpoint',
                                       point_b, '-o', 'noatime', '--devices', member_b], env=env,
                                      stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
            until(lambda: os.path.ismount(point_b), peer_owner, 15)
            assert owner.pid != peer_owner.pid
            with (point_b / 'file').open('wb') as f:
                assert f.write(B) == len(B)
                f.flush()
                os.fsync(f.fileno())
        waiting = Path(f'/sys/fs/fuse/connections/{os.minor(point_b.stat().st_dev)}/waiting')
        left = read_at(point / 'file')
        until(lambda: held.is_file() and held.stat().st_size != 0, left, 1)
        assert int(held.read_text()) == first[0]
        right = read_at(right_path)
        if args.read_width == 1:
            until(lambda: int(waiting.read_text()) >= (2 if args.same_mount else 1), right, .75)
            assert not select([right.stdout], [], [], .15)[0] and not ready_peer.exists()
        else:
            until(ready_peer.is_file, right, .75)
            exact(right, B)
        assert not select([left.stdout], [], [], 0)[0]
        os.write(gate, b'g')
        exact(left, A)
        if args.read_width == 1:
            exact(right, B)
        assert ready_peer.is_file()
        scope = 'one mount' if args.same_mount else 'two Pools'
        print(f'{scope}, {"buffered" if args.buffered_read else "direct"} shared READ width {args.read_width}: peer {"waited for release" if args.read_width == 1 else "completed before release"}; both payloads exact', flush=True)
        if not args.same_mount:
            ctl('pool', 'export', name_b)
            assert peer_owner.wait(timeout=10) == 0 and not os.path.ismount(point_b)
        export()
    finally:
        os.write(gate, b'g' * 8)
        os.close(gate)
        for process in (left, right, peer_owner, worker):
            if process is not None and process.poll() is None:
                process.kill()
                process.wait(timeout=5)
        if not args.same_mount and os.path.ismount(point_b):
            sp.run(['umount', '--lazy', '--no-canonicalize', point_b], timeout=10, check=True)


def hosted_ingress(first, A, B, C):
    global owner
    runtime = root / 'host'
    held, peer, release = (root / mark for mark in ('held', 'peer', 'release'))
    runtime.mkdir(mode=0o700)
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    worker = a = b = retry = None
    a_offset = first[0] + 132 * 1024
    b_offset = a_offset + 132 * 1024
    width = '1' if args.write_ingress == 'width-one' else '2'

    def until(check, process, timeout=3):
        deadline = time.monotonic() + timeout
        while not check():
            assert process.poll() is None and time.monotonic() < deadline, 'provider rendezvous timed out'
            time.sleep(.005)

    def line(process, expected, timeout=3):
        assert select([process.stdout], [], [], timeout)[0], expected
        line = process.stdout.readline().strip()
        assert line == expected, (expected, line, process.poll())

    def actor(path, tag, mode='success'):
        return sp.Popen([sys.executable, __file__, '--ingress-actor', path, tag, mode, str(len(B))],
                        stdout=sp.PIPE, bufsize=0)

    def selectors():
        with member.open('rb') as f:
            return [os.pread(f.fileno(), 80, offset) for offset in (282624, 286720)]

    try:
        write('target', b'')
        write('other', b'')
        export()
        marks = dict(QA_APPEND_A=str(member), QA_APPEND_B=str(member), QA_APPEND_OFFSET=str(a_offset),
                     QA_APPEND_HELD=str(held), QA_APPEND_PEER=str(peer), QA_APPEND_RELEASE=str(release))
        with (root / 'provider.log').open('xb') as log:
            worker = sp.Popen([args.provider.resolve(strict=True), runtime, width], env=dict(env, **marks),
                              stdout=log, stderr=sp.STDOUT)
        until((runtime / 'append-write').is_socket, worker)
        env['TIDEFS_EXPERIMENT_HOST_APPEND_WRITE'] = str(runtime)
        env['TIDEFS_QA_DETACHED_WRITE_INGRESS'] = '1'
        fault = args.write_ingress in ('parent-cut', 'parent-damage')
        arm = root / 'parent-arm'
        mount('hosted-ingress', extra_env=dict(LD_PRELOAD=str(args.shim), QA_PARENT_ARM=str(arm),
              QA_PARENT_MEMBER=str(member), QA_PARENT_OFFSET=str(a_offset),
              QA_PARENT_PAYLOAD_BYTES=str(len(B)), QA_PARENT_MODE=args.write_ingress)
              if fault else None)
        baseline = selectors()
        waiting = Path(f'/sys/fs/fuse/connections/{os.minor(point.stat().st_dev)}/waiting')
        interrupt = args.write_ingress in ('interrupt', 'interrupt-reuse')
        a = actor(point / 'target', 'b', 'interrupt' if interrupt else args.write_ingress)
        line(a, b'issued')
        if args.expect_ordinary_ingress:
            line(a, b'written')
            line(a, b'synced')
            assert a.wait(timeout=5) == 0 and not held.exists() and not peer.exists()
            export()
            mount('ordinary-ingress-reopen', '--read-only')
            assert (point / 'file').read_bytes() == A and (point / 'target').read_bytes() == B
            export()
            print('ordinary write and exact recovery without a provider transfer:', len(B), flush=True)
            return
        until(lambda: held.is_file() and held.stat().st_size != 0, a)
        assert int(held.read_text()) == a_offset and locations(B) == [] and selectors() == baseline
        assert (point / 'target').stat().st_size == 0
        b = actor(point / 'other', 'c')
        line(b, b'issued')
        if width == '1':
            until(lambda: int(waiting.read_text()) >= 2, b)
            assert not select([b.stdout], [], [], .2)[0] and not peer.exists() and selectors() == baseline
            os.write(gate, b'g')
        line(b, b'written')
        line(b, b'synced')
        assert b.wait(timeout=5) == 0
        assert int(peer.read_text()) == b_offset and locations(C)[0][0] == b_offset
        assert sum(x != y for x, y in zip(selectors(), baseline)) == 2
        if width == '2':
            assert not select([a.stdout], [], [], 0)[0] and a.poll() is None
            assert locations(B) == [] and (point / 'target').stat().st_size == 0
            assert (point / 'other').read_bytes() == C
            print('width=2: B fsync selected its own slot before A write replied', a_offset, b_offset, flush=True)
        else:
            print('width=1: B waited at the shared worker queue until A was released', flush=True)
        if args.write_ingress in ('owner-loss', 'timeout'):
            selected_b = selectors()
            if args.write_ingress == 'timeout':
                line(a, b'error EIO', timeout=7)
                assert a.wait(timeout=5) == 1 and locations(B) == [] and selectors() == selected_b
                print('ingress WRITE timed out; B selection unchanged', flush=True)
            owner.kill()
            assert owner.wait(timeout=5) == -9
            owner = None
            if args.write_ingress == 'owner-loss':
                assert a.wait(timeout=5) == 1 and a.stdout.read().startswith(b'error ')
            if mounted():
                sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
            takeover = sp.run([cli, 'pool', 'import', name, '--foreground', '--no-mount',
                               '--read-only', '--devices', member], env=env, capture_output=True, timeout=5)
            assert takeover.returncode != 0 and b'delegated member I/O in flight' in takeover.stderr, takeover.stderr
            os.write(gate, b'g')
            until(lambda: bool(locations(B)), worker)
            assert selectors() == selected_b
        elif fault:
            selected_b = selectors()
            arm.touch(exist_ok=False)
            os.write(gate, b'g')
            if args.write_ingress == 'parent-cut':
                assert owner.wait(timeout=5) == 197
            else:
                line(a, b'error EIO')
                assert 'QA_PARENT_DAMAGED_AFTER_BARRIER' in (root / 'hosted-ingress.log').read_text()
                owner.kill()
                assert owner.wait(timeout=5) == -9
            owner = None
            assert a.wait(timeout=5) == 1 and not arm.exists() and selectors() == selected_b
            if mounted():
                sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
            print('parent barrier fault did not select A:', args.write_ingress, flush=True)
        elif interrupt:
            import signal
            a.send_signal(signal.SIGUSR1)
            time.sleep(.2)
            os.write(gate, b'g')
            line(a, b'error EINTR')
            assert a.wait(timeout=5) == 1
            [(discarded_slot, discarded_birth)] = locations(B)
            assert discarded_slot == a_offset
            assert (point / 'target').read_bytes() == b''
            print('interrupted ingress returned EINTR; the transferred body remained unselected', flush=True)
            if args.write_ingress == 'interrupt-reuse':
                replacement = hashlib.shake_256(b'd').digest(len(B))
                prior = selectors()
                held.unlink()
                retry = actor(point / 'target', 'd')
                line(retry, b'issued')
                until(lambda: held.is_file() and held.stat().st_size != 0, retry)
                assert int(held.read_text()) == discarded_slot
                assert locations(B) == [(discarded_slot, discarded_birth)] and not locations(replacement)
                assert selectors() == prior and (point / 'target').read_bytes() == b''
                assert (point / 'other').read_bytes() == C
                os.write(gate, b'g')
                line(retry, b'written')
                line(retry, b'synced')
                assert retry.wait(timeout=5) == 0
                [(retry_slot, retry_birth)] = locations(replacement)
                assert retry_slot == discarded_slot and retry_birth > discarded_birth and not locations(B)
                assert sum(x != y for x, y in zip(selectors(), prior)) == 2
                assert (point / 'target').read_bytes() == replacement
                owner.kill()
                assert owner.wait(timeout=5) == -9
                owner = None
                if mounted():
                    sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
                print('reused discarded slot with a new birth, then killed owner after fsync',
                      retry_slot, discarded_birth, retry_birth, flush=True)
            else:
                export()
        else:
            if width == '2':
                os.write(gate, b'g')
            line(a, b'written')
            line(a, b'synced')
            assert a.wait(timeout=5) == 0
            assert locations(B)[0][0] == a_offset
            if args.write_ingress == 'scrub':
                target = ('pool', 'scrub', name)
                scrub(*target, clean=True)

                def check_exact_damage():
                    report = scrub(*target, clean=False)
                    assert report['blocks_unreadable'] + report['blocks_corrupt'] == 1, report
                    assert report['findings'][0]['block_id']['kind'] == 'content-chunk', report
                    assert (point / 'target').read_bytes() == B
                    assert (point / 'file').read_bytes() == A

                corrupt_and_restore(b_offset, check_exact_damage)
                scrub(*target, clean=True)
            if args.write_ingress == 'success-cut':
                owner.kill()
                assert owner.wait(timeout=5) == -9
                owner = None
                if mounted():
                    sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
            else:
                export()
        del env['TIDEFS_EXPERIMENT_HOST_APPEND_WRITE'], env['TIDEFS_QA_DETACHED_WRITE_INGRESS']
        mount('ingress-reopen', '--read-only')
        assert (point / 'file').read_bytes() == A
        if args.write_ingress == 'interrupt-reuse':
            assert (point / 'target').read_bytes() == replacement
        elif args.write_ingress in ('owner-loss', 'timeout', 'interrupt', 'parent-cut', 'parent-damage'):
            assert (point / 'target').read_bytes() == b''
        else:
            assert (point / 'target').read_bytes() == B
        assert (point / 'other').read_bytes() == C
        export()
        print('exact cold root and payloads:', args.write_ingress, flush=True)
    finally:
        os.write(gate, b'g' * 8)
        os.close(gate)
        for process in (a, b, retry, worker):
            if process is not None and process.poll() is None:
                process.kill()
                process.wait(timeout=5)


def hosted_fsync_contention(A, B):
    global owner
    runtime = root / 'host'
    runtime.mkdir(mode=0o700)
    arm = root / 'fsync-arm'
    held = root / 'provider-posted'
    release = root / 'release'
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    write('target', b'')
    export()
    worker = None
    fd = None
    try:
        marks = dict(QA_APPEND_A=str(member), QA_APPEND_HELD=str(held), QA_APPEND_RELEASE=str(release))
        with (root / 'provider.log').open('xb') as log:
            worker = sp.Popen([args.provider, runtime, '1'], env=dict(env, **marks), stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 3
        while not (runtime / 'append-write').is_socket():
            assert worker.poll() is None and time.monotonic() < until
            time.sleep(.005)
        mount('fsync-contention', extra_env=dict(TIDEFS_EXPERIMENT_HOST_APPEND_WRITE=str(runtime),
                                                QA_FSYNC_CONTENTION=str(arm)))
        fd = os.open(point / 'target', os.O_RDWR)
        assert os.write(fd, B) == len(B)
        assert not held.exists() and not locations(B)
        arm.write_text(args.fsync_contention)
        try:
            os.fsync(fd)
        except OSError as error:
            assert args.expect_prepost_busy and error.errno == errno.EBUSY, error
        else:
            assert not args.expect_prepost_busy, 'old route did not report EBUSY'
        assert not arm.exists(), 'did not reach the contested acquisition'
        marker = f'QA_FSYNC_REFUSED {args.fsync_contention}'
        assert (root / 'fsync-contention.log').read_text().splitlines().count(marker) == 1
        assert not held.exists(), 'fallback unexpectedly submitted a transfer'
        assert len(locations(B)) == int(not args.expect_prepost_busy)
        owner.kill()
        assert owner.wait(timeout=5) == -9
        owner = None
        if mounted():
            sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
        closing, fd = fd, None
        try:
            os.close(closing)
        except OSError as error:
            assert error.errno == errno.ENOTCONN, error
        mount('fsync-contention-reopen', '--read-only')
        assert (point / 'file').read_bytes() == A
        assert (point / 'target').read_bytes() == (b'' if args.expect_prepost_busy else B)
        export()
        print('pre-transfer', args.fsync_contention,
              'refused and old data preserved' if args.expect_prepost_busy else 'ordinary fsync and exact cold bytes',
              flush=True)
    finally:
        os.write(gate, b'g')
        os.close(gate)
        if worker is not None and worker.poll() is None:
            worker.kill()
            worker.wait(timeout=5)
        if fd is not None:
            os.close(fd)


def hosted_write(first, A, B):
    global owner
    close = args.held_close is not None
    outcome = args.held_close if close else args.held_write
    runtime = root / 'host'
    held, release = (root / mark for mark in ('held', 'release'))
    runtime.mkdir(mode=0o700)
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    worker = actor = guard = None

    def until(check, process, timeout):
        deadline = time.monotonic() + timeout
        while not check():
            assert process.poll() is None and time.monotonic() < deadline, 'provider rendezvous timed out'
            time.sleep(.005)

    def selectors():
        with member.open('rb') as f:
            return [os.pread(f.fileno(), 80, offset) for offset in (282624, 286720)]

    def line(process, expected, timeout=3):
        assert select([process.stdout], [], [], timeout)[0], expected
        actual = process.stdout.readline().strip()
        assert actual == expected, actual

    try:
        write('target', b'')
        export()
        marks = dict(QA_APPEND_A=str(member), QA_APPEND_HELD=str(held), QA_APPEND_RELEASE=str(release))
        with (root / 'provider.log').open('xb') as log:
            worker = sp.Popen([args.provider.resolve(strict=True), runtime, '1'], env=dict(env, **marks),
                              stdout=log, stderr=sp.STDOUT)
        until((runtime / 'append-write').is_socket, worker, 3)
        env['TIDEFS_EXPERIMENT_HOST_APPEND_WRITE'] = str(runtime)
        mount('hosted-write')
        guard = sp.Popen([sys.executable, __file__, '--ready-read-actor', point / 'file'],
                         stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
        line(guard, b'open')
        baseline = selectors()
        verb = '--close-actor' if close else ('--write-timeout-actor' if outcome == 'timeout' else '--write-actor')
        actor = sp.Popen([sys.executable, __file__, verb, point / 'target'],
                         stdout=sp.PIPE, stderr=sp.PIPE, bufsize=0)
        line(actor, b'written')
        until(lambda: held.is_file() and held.stat().st_size != 0, actor, 2)
        offset = int(held.read_text())
        assert offset == first[0] + 132 * 1024, (offset, first)
        assert selectors() == baseline and locations(B) == []
        guard.stdin.write(b'g')
        guard.stdin.flush()
        line(guard, f'data {len(A)} {hashlib.sha256(A).hexdigest()}'.encode())
        # The read may reply while FLUSH/RELEASE still waits for the writer.
        assert not select([actor.stdout], [], [], 0)[0] and selectors() == baseline
        print('host WRITE held at detached slot', offset, 'no selector changed; same-mount read exact', flush=True)
        if outcome != 'success':
            if outcome == 'timeout':
                line(actor, b'error EIO', timeout=7)
                if not close:
                    line(actor, b'error EIO')
                assert actor.wait(timeout=5) == int(close)
                assert selectors() == baseline and locations(B) == []
                print('close refused' if close else 'fsync and retry refused before WRITE worker release', flush=True)
            owner.kill()
            assert owner.wait(timeout=5) == -9
            owner = None
            if outcome == 'owner-loss':
                assert actor.wait(timeout=5) != 0 and b'synced' not in actor.stdout.read()
            if mounted():
                sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
            assert not mounted()
            takeover = sp.run([cli, 'pool', 'import', name, '--foreground', '--no-mount',
                               '--read-only', '--devices', member], env=env,
                              capture_output=True, timeout=5)
            assert takeover.returncode != 0 and b'delegated member I/O in flight' in takeover.stderr, takeover.stderr
            assert selectors() == baseline and locations(B) == []
            print('fresh read-only import refused until the WRITE worker releases custody', flush=True)
            os.write(gate, b'g')
            until(lambda: bool(locations(B)), worker, 3)
            assert selectors() == baseline
        else:
            os.write(gate, b'g')
            if close:
                line(actor, b'closed')
            line(actor, b'synced')
            assert actor.wait(timeout=5) == 0
            assert sum(a != b for a, b in zip(selectors(), baseline)) == 2
            [(actual, birth)] = locations(B)
            assert actual == offset and birth > first[1]
            print('selected hosted slot', actual, birth, flush=True)
            export()
        del env['TIDEFS_EXPERIMENT_HOST_APPEND_WRITE']
        mount('hosted-write-reopen', '--read-only')
        assert (point / 'file').read_bytes() == A
        assert (point / 'target').read_bytes() == (B if outcome == 'success' else b'')
        export()
    finally:
        os.write(gate, b'g' * 8)
        os.close(gate)
        for process in (actor, guard, worker):
            if process is not None and process.poll() is None:
                process.kill()
                process.wait(timeout=5)


def hosted_case(first, original, A, B, C):
    runtime = root / 'host'
    held, release, released = (root / mark for mark in ('held', 'release', 'released'))
    runtime.mkdir(mode=0o700)
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    worker = actor = None
    D = hashlib.shake_256(b'after terminal release').digest(len(A))

    def until(check, timeout):
        deadline = time.monotonic() + timeout
        while not check():
            assert worker.poll() is None and time.monotonic() < deadline, 'provider rendezvous timed out'
            time.sleep(.005)

    def reply(expected):
        assert select([actor.stdout], [], [], 4)[0], 'FUSE reply did not complete'
        actual = actor.stdout.readline().strip()
        assert actual == expected, actual
        assert actor.wait(timeout=3) == 0

    try:
        export()
        marks = dict(QA_READ_MEMBER=str(member), QA_READ_HELD=str(held),
                     QA_READ_RELEASE=str(release), QA_READ_RELEASED=str(released))
        with (root / 'provider.log').open('xb') as log:
            worker = sp.Popen([args.provider.resolve(strict=True), runtime, '1'], env=dict(env, **marks),
                              stdout=log, stderr=sp.STDOUT)
        until((runtime / 'manifest-read').is_socket, 3)
        env['TIDEFS_EXPERIMENT_HOST_FILE_READ'] = str(runtime)
        mount('hosted')
        actor = sp.Popen([sys.executable, __file__, read_actor, point / 'file'],
                         stdout=sp.PIPE, stderr=sp.PIPE)
        until(lambda: held.is_file() and held.stat().st_size != 0, 1.5)
        assert int(held.read_text()) == first[0]
        if args.held_read == 'timeout':
            reply(b'error EIO')
            assert not released.exists()
        # B supersedes the read's committed birth. C would reuse slot zero
        # if the allocator confused root release with terminal custody.
        if args.held_read == 'progress':
            # This write targets a different inode, so it does not depend on
            # the kernel's page locks for the held buffered read.
            write('other', C)
            assert not released.exists() and locations(A) == original
            assert locations(C)[0][0] == first[0] + 132 * 1024
            assert not select([actor.stdout], [], [], 0)[0], 'READ returned before release'
            print('same-mount sibling fsync completed before READ worker release', locations(C), flush=True)
            os.write(gate, b'g')
            reply(f'data {len(A)} {hashlib.sha256(A).hexdigest()}'.encode())
            until(released.is_file, 2)
            export()
            del env['TIDEFS_EXPERIMENT_HOST_FILE_READ']
            mount('hosted-reopen', '--read-only')
            assert (point / 'file').read_bytes() == A and (point / 'other').read_bytes() == C
            export()
            return
        write('file', B)
        write('other', C)
        assert not released.exists() and locations(A) == original
        assert locations(B)[0][0] == first[0] + 132 * 1024
        assert locations(C)[0][0] == first[0] + 2 * 132 * 1024
        if args.held_read == 'stale':
            assert not select([actor.stdout], [], [], 0)[0]
        print('held hosted read; same-mount writes synced at', locations(B), locations(C), flush=True)
        os.write(gate, b'g')
        if args.held_read == 'stale':
            reply(b'error EAGAIN')
        until(released.is_file, 2)
        # Observe another successful request on the same host READ lane.
        # Its admission proves the timed-out slot was collected, rather than
        # guessing that a sideband worker marker means custody ended.
        retry_deadline = time.monotonic() + 1.5
        held.unlink()
        while not held.exists():
            assert time.monotonic() < retry_deadline, 'host READ slot did not rearm'
            os.write(gate, b'g')
            actor = sp.Popen([sys.executable, __file__, read_actor, point / 'file'],
                             stdout=sp.PIPE, stderr=sp.PIPE)
            reply(f'data {len(B)} {hashlib.sha256(B).hexdigest()}'.encode())
        write('last', D)
        [(offset, birth)] = locations(D)
        assert offset == first[0] and birth > first[1]
        print('terminal hosted read; reused original offset at later birth', offset, birth, flush=True)
        export()
        del env['TIDEFS_EXPERIMENT_HOST_FILE_READ']
        mount('hosted-reopen', '--read-only')
        for path, want in [('file', B), ('other', C), ('last', D)]:
            assert (point / path).read_bytes() == want
        export()
    finally:
        os.write(gate, b'g' * 8)
        os.close(gate)
        for proc in (actor, worker):
            if proc is not None and proc.poll() is None:
                proc.kill()
                proc.wait(timeout=5)


def grouped_directory(first, guard):
    global owner
    started = time.monotonic()
    count = 272
    bodies = {f'small-{i:03d}': hashlib.shake_256(f'group-file-{i}'.encode()).digest(4096)
              for i in range(count)}

    def sync_directory():
        fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def verify(expected):
        assert set(p.name for p in point.iterdir()) == set(expected) | {'file'}
        assert (point / 'file').read_bytes() == guard
        for name, body in expected.items():
            assert (point / name).read_bytes() == body, name

    def page_records():
        groups = {}
        magic = b'TFSBGRP1'
        with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
            offset = 0
            while (at := media.find(magic, offset)) >= 0:
                offset = at + len(magic)
                if at < 96 or media[at-96:at-88] != b'VLOSREC1':
                    continue
                birth, length = struct.unpack_from('<QQ', media, at - 96 + 16)
                group, count = struct.unpack_from('<HH', media, offset)
                if 1 <= count <= 32 and length == 12 + count * 91:
                    groups.setdefault(group, set()).add((birth, at))
        return groups

    for filename, body in bodies.items():
        with (point / filename).open('xb', buffering=0) as f:
            assert f.write(body) == len(body)
    sync_directory()
    [(wide, wide_birth)] = locations(bodies['small-271'])
    assert wide == first[0] + 272 * 132 * 1024 and wide_birth > first[1]
    [(old, old_birth)] = locations(bodies['small-255'])
    assert old == first[0] + 256 * 132 * 1024
    ctl('snapshot', 'create', name + '@wide')
    (point / 'small-255').unlink()
    sync_directory()
    retained = hashlib.shake_256(b'next while snapshot holds old slot').digest(4096)
    write('retained-guard', retained)
    bodies['retained-guard'] = retained
    assert locations(retained)[0][0] != old
    assert ctl('snapshot', 'extract', name + '@wide', '/small-255') == bodies.pop('small-255')
    if args.cut:
        export()
        mount('grouped-before-cut', inject=True)
        (root / 'arm').touch(exist_ok=False)
        removal = sp.run([cli, 'snapshot', 'destroy', name + '@wide'], env=env,
                         stdin=sp.DEVNULL, capture_output=True, timeout=15)
        assert removal.returncode != 0, 'interrupted snapshot removal returned success'
        preserved = args.cut == 'cut-first'
        code = owner.wait(timeout=12)
        assert code == (192 if preserved else 193), (code, removal.stderr)
        owner = None
        (root / 'arm').unlink()
        if mounted():
            sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
        mount('grouped-cut-reopen', '--read-only')
        verify(bodies)
        snapshots = ctl('snapshot', 'list', name).splitlines()
        assert any(line.startswith(b"snapshot 'wide' (") for line in snapshots) == preserved, snapshots
        if preserved:
            old_bytes = hashlib.shake_256(b'group-file-255').digest(4096)
            assert ctl('snapshot', 'extract', name + '@wide', '/small-255') == old_bytes
        export()
        mount('grouped-cut-writable')
    else:
        preserved = False
        before_pages = page_records() if args.paged_check else {}
        ctl('snapshot', 'destroy', name + '@wide')
        sync_directory()
        if args.paged_check:
            after_pages = page_records()
            assert set(before_pages) == set(after_pages) == set(range(9))
            added = {group: after_pages[group] - before_pages[group] for group in after_pages}
            assert {group for group, records in added.items() if records} == {8}, added
            print('snapshot release wrote only allocation group 8', flush=True)
    reused = hashlib.shake_256(b'next after snapshot releases old slot').digest(4096)
    write('reused', reused)
    bodies['reused'] = reused
    [(at, birth)] = locations(reused)
    assert (at != old if preserved else at == old) and birth > old_birth
    verify(bodies)
    print('grouped directory before cut', count, 'slot 256 protected' if preserved else 'slot 256 reissued', old_birth, birth,
          'elapsed', round(time.monotonic() - started, 3), flush=True)
    owner.kill()
    assert owner.wait(timeout=5) == -9
    owner = None
    if mounted():
        sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
    mount('grouped-reopen', '--read-only')
    verify(bodies)
    export()
    print('grouped directory exact cold files', len(bodies) + 1, flush=True)
    if args.paged_check == 'reuse-damage':
        # Snapshot release can reselect an older immutable page with the
        # same bytes. Damage each physical candidate for group 0, not just
        # the latest one. Leave the index, selectors and other groups intact.
        offsets = sorted({payload + 12 + 11 for _, payload in page_records()[0]})
        assert offsets
        with member.open('r+b', buffering=0) as f:
            saved = {at: os.pread(f.fileno(), 1, at) for at in offsets}
            try:
                for at, byte in saved.items():
                    assert os.pwrite(f.fileno(), bytes([byte[0] ^ 1]), at) == 1
                os.fsync(f.fileno())
                with (root / 'damaged.log').open('wb') as log:
                    failed = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--read-only',
                                       '--mountpoint', point, '--devices', member], env=env,
                                      stdout=log, stderr=log)
                    try:
                        assert failed.wait(timeout=8) != 0 and not mounted()
                    except sp.TimeoutExpired:
                        failed.kill()
                        failed.wait(timeout=5)
                        if mounted():
                            sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
                        raise AssertionError((root / 'damaged.log').read_text())
            finally:
                for at, byte in saved.items():
                    assert os.pwrite(f.fileno(), byte, at) == 1
                os.fsync(f.fileno())
        mount('grouped-repaired', '--read-only')
        verify(bodies)
        export()
        print('damaged selected group prevented import; restored bytes recovered', flush=True)



A, B, C = [hashlib.shake_256(tag).digest(128 << 10) for tag in (b'a', b'b', b'c')]
print('fixture', root, name, flush=True)
try:
    ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
    env['TIDEFS_QA_DETACHED_FILE_ROOT'] = '1'
    if args.group_directory:
        env['TIDEFS_QA_DETACHED_FILE_SLOTS'] = '320'
    mount('write')
    write('file', A)
    result = locations(A)
    assert len(result) == 1, (result, (root / 'write.log').read_text())
    first, first_birth = result[0]
    print('first', first, first_birth, flush=True)
    assert (point / 'file').read_bytes() == A
    if args.fsync_contention:
        hosted_fsync_contention(A, B)
        sys.exit(0)
    if args.group_directory:
        grouped_directory(result[0], A)
        sys.exit(0)
    if args.write_ingress:
        hosted_ingress(result[0], A, B[:args.ingress_bytes], C[:args.ingress_bytes])
        sys.exit(0)
    if args.held_close:
        hosted_write(result[0], A, hashlib.shake_256(b'close').digest(4096))
        sys.exit(0)
    if args.held_write:
        hosted_write(result[0], A, B)
        sys.exit(0)
    if args.held_read:
        hosted_case(result[0], result, A, B, C)
        sys.exit(0)
    if args.read_width:
        hosted_read_width(result[0], A, B)
        sys.exit(0)
    ctl('snapshot', 'create', name + '@hold')
    write('file', b'')
    write('other', B)
    assert locations(A) == result
    held = locations(B)
    assert len(held) == 1 and held[0][0] == first + 132 * 1024, held
    assert ctl('snapshot', 'extract', name + '@hold', '/file') == A
    export()
    # After remount the surviving typed snapshot must still own the slot.
    mount('retained-reopen', inject=bool(args.cut))
    assert ctl('snapshot', 'extract', name + '@hold', '/file') == A
    assert (point / 'other').read_bytes() == B
    if args.scrub:
        target = ('snapshot', 'scrub', name + '@hold')
        scrub(*target, clean=True)
        def damaged_snapshot():
            report = scrub(*target, clean=False)
            assert report.get('scan_error'), report
            assert (point / 'other').read_bytes() == B
        corrupt_and_restore(first, damaged_snapshot)
        scrub(*target, clean=True)
    preserved = args.cut == 'cut-first'
    if args.cut:
        (root / 'arm').touch(exist_ok=False)
        removal = sp.run([cli, 'snapshot', 'destroy', name + '@hold'], env=env,
                         stdin=sp.DEVNULL, capture_output=True, timeout=15)
        assert removal.returncode != 0, 'interrupted destroy returned success'
        code = owner.wait(timeout=12)
        assert code == (192 if preserved else 193), (code, removal.stderr)
        owner = None
        (root / 'arm').unlink()
        if mounted():
            sp.run(['umount', '--lazy', '--no-canonicalize', point], timeout=10, check=True)
        assert not mounted()
        print('cut', args.cut, code, flush=True)
        mount('after-cut', '--read-only')
        assert (point / 'file').read_bytes() == b'' and (point / 'other').read_bytes() == B
        listing = ctl('snapshot', 'list', name).splitlines()
        assert any(line.startswith(b"snapshot 'hold' (") for line in listing) == preserved, listing
        if preserved:
            assert ctl('snapshot', 'extract', name + '@hold', '/file') == A
        export()
        mount('writable-after-cut')
    else:
        ctl('snapshot', 'destroy', name + '@hold')
    write('file', C)
    [(now, birth)] = locations(C)
    expected = first + (2 * 132 * 1024 if preserved else 0)
    assert now == expected and birth > first_birth, (now, birth, expected, first_birth)
    if preserved:
        assert ctl('snapshot', 'extract', name + '@hold', '/file') == A
    print('reused', now, birth, 'retained sibling', held[0], flush=True)
    if args.scrub:
        target = ('pool', 'scrub', name)
        clean = scrub(*target, clean=True)
        assert clean['blocks_clean'] >= 4, clean
        def damaged_live_file():
            report = scrub(*target, clean=False)
            assert report['blocks_unreadable'] + report['blocks_corrupt'] == 1, report
            assert report['findings'][0]['block_id']['kind'] == 'content-chunk', report
            assert (point / 'other').read_bytes() == B
        corrupt_and_restore(now, damaged_live_file)
        scrub(*target, clean=True)
    export()
    mount('released-reopen')
    assert (point / 'file').read_bytes() == C and (point / 'other').read_bytes() == B
    assert locations(A) == (result if preserved else [])
    export()
    print('ordinary FUSE fsync, snapshot, exact slot turnover, and clean reopen verified', flush=True)
finally:
    if owner is not None:
        if mounted():
            try:
                ctl('pool', 'export', name)
            except Exception:
                sp.run(['umount', '-l', point], timeout=10, check=False)
        if owner.poll() is None:
            owner.terminate()
            try:
                owner.wait(timeout=8)
            except sp.TimeoutExpired:
                owner.kill()
                owner.wait(timeout=8)
        if (root / 'write.log').exists():
            for log in sorted(root.glob('*.log')):
                print(log.name, log.read_text(errors='replace')[-6000:], flush=True)
    assert not mounted()
