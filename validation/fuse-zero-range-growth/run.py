#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import ctypes
import errno
import fcntl
import hashlib
import mmap
import os
from pathlib import Path
import secrets
import select
import signal
import stat
import subprocess as sp
import sys
import tempfile
import time

MIB = 1 << 20
PAGE = 4096
KEEP_SIZE = 0x01
PUNCH_HOLE = 0x02
ZERO_RANGE = 0x10
TAIL_WITNESS = b'tidefs:allocate:short-tail-rewrite-witness'


def check_partial_copy_append(root, phase):
    failures = []
    expected = {}
    source = root / f'{phase}-source'
    source.write_bytes(b'A' * PAGE + b'B' * PAGE + b'C' * PAGE)
    initial = b'D' * (3 * PAGE)
    replacement = b'replacement'
    with source.open('rb') as src:
        for opened_append in (False, True):
            for detached in (False, True):
                path = root / f'{phase}-{opened_append}-{detached}'
                path.write_bytes(initial)
                fd = os.open(path, os.O_RDWR | (os.O_APPEND if opened_append else 0))
                try:
                    if detached:
                        path.unlink()
                        path.write_bytes(replacement)
                    original_flags = fcntl.fcntl(fd, fcntl.F_GETFL)
                    contents = initial
                    for append in (opened_append, not opened_append, opened_append):
                        flags = original_flags | os.O_APPEND if append else original_flags & ~os.O_APPEND
                        fcntl.fcntl(fd, fcntl.F_SETFL, flags)
                        assert bool(fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_APPEND) == append
                        try:
                            result = os.copy_file_range(src.fileno(), fd, PAGE, 0 if append else PAGE, PAGE)
                        except OSError as exc:
                            result = -exc.errno
                        if not append:
                            contents = initial[:PAGE] + b'B' * PAGE + initial[2 * PAGE:]
                        if result != (-errno.EBADF if append else PAGE):
                            failures.append((path.name, append, 'result', result))
                        if os.pread(fd, len(initial) + PAGE, 0) != contents:
                            failures.append((path.name, append, 'bytes or EOF'))
                    os.fsync(fd)
                finally:
                    os.close(fd)
                expected[path] = replacement if detached else contents
                if detached and path.read_bytes() != replacement:
                    failures.append((path.name, 'replacement bytes'))
    return failures, expected


def check_regular_file_readiness(path, phase, access_modes):
    ready = select.POLLIN | select.POLLRDNORM | select.POLLOUT | select.POLLWRNORM
    unavailable = select.POLLPRI | select.POLLRDBAND | select.POLLWRBAND
    cases = (0, select.POLLIN, select.POLLOUT, unavailable, ready | unavailable)
    mismatches = []
    for access_mode in access_modes:
        fd = os.open(path, access_mode)
        try:
            for events in cases:
                poll = select.poll()
                poll.register(fd, events)
                expected = [(fd, events & ready)] if events & ready else []
                observed = poll.poll(0)
                if observed != expected:
                    mismatches.append((phase, access_mode, hex(events), observed, expected))
            selected = select.select([fd], [fd], [fd], 0)
            if selected != ([fd], [fd], []):
                mismatches.append((phase, access_mode, 'select', selected))
            try:
                assert os.pread(fd, 1, 0) == b'p'
            except OSError as error:
                assert access_mode == os.O_WRONLY and error.errno == errno.EBADF
            else:
                assert access_mode != os.O_WRONLY
            try:
                assert os.pwrite(fd, b'p', 0) == 1
            except OSError as error:
                assert access_mode == os.O_RDONLY and error.errno == errno.EBADF
            else:
                assert access_mode != os.O_RDONLY
                os.fsync(fd)
        finally:
            os.close(fd)
    print(f'{phase}: {len(access_modes)} access modes, {len(mismatches)} readiness mismatches', flush=True)
    for mismatch in mismatches:
        print(mismatch, flush=True)
    return mismatches


def run(cli, scratch, mode):
    row = Path(tempfile.mkdtemp(prefix='fuse-zero-range-growth-', dir=scratch))
    print(f'fixture: {row}', flush=True)
    member = row / 'member'
    with member.open('xb') as f:
        f.truncate(64 * MIB)
    mount = row / 'mnt'
    mount.mkdir()
    name = 'zerogrowth' + secrets.token_hex(4)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='53' * 32)
    owner = None
    fallocate = ctypes.CDLL(None, use_errno=True).fallocate
    fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_longlong, ctypes.c_longlong]

    def ctl(*args):
        return sp.check_output([cli, *args], env=env, text=True, timeout=30)

    def start(phase, fault_env=None, options=()):
        nonlocal owner
        with (row / f'{phase}.log').open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                              '--mountpoint', mount, '--devices', member, *options], env=env | (fault_env or {}),
                             stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 20
        while time.monotonic() < until and owner.poll() is None:
            if os.path.ismount(mount):
                assert sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'FSTYPE'],
                                       text=True, timeout=5).strip() == 'fuse'
                return
            time.sleep(.025)
        raise AssertionError(f'FUSE did not start: {phase}')

    def stop():
        nonlocal owner
        ctl('pool', 'export', name)
        assert owner.wait(timeout=15) == 0 and not os.path.ismount(mount)
        owner = None

    def sync_dir():
        fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def preallocated_half_block():
        length = 128 * 1024
        half = 2048
        first = bytes([0xaa]) * half
        second = bytes([0xbb]) * half
        third = bytes([0xdd]) * half
        before = bytearray(length)
        before[4096:6144] = first
        before[65536:67584] = second
        after = bytearray(before)
        after[67584:69632] = third

        def verify(fd, label, phase, expected, inode):
            st = os.fstat(fd)
            observed = os.pread(fd, length + 1, 0)
            assert (st.st_ino, st.st_size) == (inode, length), (label, phase, st)
            assert observed == expected, label

        for label in ('strict', 'writeback'):
            options = ('--coherency', label, '--options', 'noatime')
            if label == 'writeback':
                options += ('--writeback-cache',)
            path = mount / f'{label}-preallocated-half'
            start(f'{label}-preallocated-half-initial', options=options)
            with path.open('x+b', buffering=0) as writer:
                fd = writer.fileno()
                inode = os.fstat(fd).st_ino
                assert os.pwrite(fd, first, 4096) == half
                assert fallocate(fd, 0, 0, length) == 0, (label, ctypes.get_errno())
                assert os.pwrite(fd, second, 65536) == half
                os.fsync(fd)
                verify(fd, label, 'first-live', before, inode)
            sync_dir()
            stop()
            start(f'{label}-preallocated-half-rewrite', options=options)
            with path.open('r+b', buffering=0) as writer:
                fd = writer.fileno()
                verify(fd, label, 'first-reopened', before, inode)
                assert os.pwrite(fd, third, 67584) == half
                verify(fd, label, 'second-live', after, inode)
                os.fsync(fd)
            stop()
            start(f'{label}-preallocated-half-readonly', options=options + ('--read-only',))
            with path.open('rb', buffering=0) as reader:
                assert os.fstatvfs(reader.fileno()).f_flag & os.ST_RDONLY
                verify(reader.fileno(), label, 'second-reopened', after, inode)
            stop()
        print('preallocated half-block writes preserved both halves and all holes', flush=True)

    def truncate_into_hole():
        kib = 1024
        initial = b'\xaa' * (128 * kib)
        remote = b'\xbb' * (32 * kib)
        cut = 160 * kib
        expected = initial + bytes(cut - len(initial))
        for profile in ('strict', 'writeback'):
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            for flush in (False, True):
                label = f'truncate-hole-{profile}-flush-{int(flush)}'
                path = mount / label
                start(label, options=options)
                with path.open('x+b', buffering=0) as writer:
                    fd = writer.fileno()
                    assert os.pwrite(fd, initial, 0) == len(initial)
                    os.fsync(fd)
                    sync_dir()
                    inode = os.fstat(fd).st_ino
                    assert os.pwrite(fd, remote, 256 * kib) == len(remote)
                    assert os.fstat(fd).st_size == 288 * kib
                    if flush:
                        os.fsync(fd)
                    os.ftruncate(fd, cut)
                # Clean export is the only persistence boundary after truncate.
                stop()
                start(f'{label}-reopen', options=options + ('--read-only',))
                with path.open('rb') as reader:
                    st = os.fstat(reader.fileno())
                    assert os.fstatvfs(reader.fileno()).f_flag & os.ST_RDONLY
                    assert (st.st_ino, st.st_size) == (inode, cut), (label, st)
                    observed = reader.read(cut + 1)
                    assert observed == expected, label
                (row / f'{label}.recovered.bin').write_bytes(observed)
                stop()
                print(f'{label}: exact prefix and zero suffix at EOF {cut}', flush=True)

    def allocation_times():
        cases = (
            ('allocate-inside', 0, PAGE, 3 * PAGE, 16),
            ('allocate-existing', 0, 0, 3 * PAGE, 8),
            ('allocate-grow', 0, 4 * PAGE, 5 * PAGE, 16),
            ('reserve-beyond', KEEP_SIZE, 4 * PAGE, 3 * PAGE, 16),
            ('reserve-inside', KEEP_SIZE, PAGE, 3 * PAGE, 16),
            ('reserve-existing', KEEP_SIZE, 0, 3 * PAGE, 8),
        )
        payload = hashlib.shake_256(b'allocation timestamps').digest(PAGE)

        def times(st):
            return (st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns)

        start('allocate-times')
        expected = {}
        for label, flags, offset, size, blocks in cases:
            path = mount / label
            with path.open('x+b', buffering=0) as f:
                fd = f.fileno()
                assert f.write(payload) == len(payload)
                os.ftruncate(fd, 3 * PAGE)
                os.utime(fd, ns=(1_000_000_000, 1_000_000_000))
                os.fsync(fd)
                before = os.fstat(fd)
                if label == 'reserve-beyond':
                    assert fallocate(fd, flags, offset, 0) == -1 and ctypes.get_errno() == errno.EINVAL
                    assert times(os.fstat(fd)) == times(before)
                assert fallocate(fd, flags, offset, PAGE) == 0, ctypes.get_errno()
                after = os.fstat(fd)
                assert (after.st_size, after.st_blocks) == (size, blocks), label
                assert after.st_atime_ns == before.st_atime_ns, label
                assert after.st_mtime_ns > before.st_mtime_ns and after.st_ctime_ns > before.st_ctime_ns, (
                    label, times(before), times(after))
                os.fsync(fd)
                expected[path] = (size, blocks, times(after))
        sync_dir()
        stop()
        start('reopen-after-allocation')
        for path, (size, blocks, timestamps) in expected.items():
            st = path.stat()
            assert (st.st_size, st.st_blocks, times(st)) == (size, blocks, timestamps), path.name
            assert path.read_bytes() == payload.ljust(size, b'\x00'), path.name
        stop()
        print('ordinary allocation and KEEP_SIZE advanced mtime and ctime without changing atime', flush=True)

    def punch_reservations():
        start('initial')
        payload = hashlib.shake_256(b'bytes preserved by KEEP_SIZE punch').digest(2 * PAGE)
        targets = {mount / 'crossing': payload, mount / 'empty': b''}
        for path, data in targets.items():
            with path.open('xb', buffering=0) as f:
                assert f.write(data) == len(data)
                os.fsync(f.fileno())
        sync_dir()
        expected = {}
        for path, data in targets.items():
            with path.open('r+b', buffering=0) as f:
                before = os.fstat(f.fileno()).st_blocks

                def check(blocks, contents):
                    st = os.fstat(f.fileno())
                    assert st.st_size == len(contents), (path.name, st.st_size)
                    assert st.st_blocks == blocks, (path.name, st.st_blocks, blocks)
                    assert os.pread(f.fileno(), len(contents) + PAGE, 0) == contents, path.name

                def edit(mode, first, count):
                    assert fallocate(f.fileno(), mode, first * PAGE, count * PAGE) == 0, (
                        path.name, first, count, ctypes.get_errno())

                blocks_per_page = PAGE // 512
                edit(KEEP_SIZE, 2, 6)
                check(before + 6 * blocks_per_page, data)
                edit(PUNCH_HOLE | KEEP_SIZE, 4, 2)
                check(before + 4 * blocks_per_page, data)
                # Keep the reservations on both sides of the released gap.
                edit(PUNCH_HOLE | KEEP_SIZE, 4, 2)
                edit(PUNCH_HOLE | KEEP_SIZE, 8, 2)
                blocks = before + 4 * blocks_per_page
                check(blocks, data)
                if data:
                    edit(PUNCH_HOLE | KEEP_SIZE, 1, 2)
                    data = data[:PAGE] + bytes(PAGE)
                    blocks -= 2 * blocks_per_page
                    check(blocks, data)
                os.fdatasync(f.fileno())
                expected[path] = (len(data), blocks, data)
        stop()
        start('reopen')
        for path, want in expected.items():
            st = path.stat()
            assert (st.st_size, st.st_blocks, path.read_bytes()) == want, path.name
        stop()
        print('punch released exact reservations at and past EOF; size, bytes, and remaining blocks survived reopen',
              flush=True)

    def shrink_reservations():
        path = mount / 'target'
        data = TAIL_WITNESS + hashlib.shake_256(b'committed shrink prefix').digest(2 * PAGE - len(TAIL_WITNESS))
        arm, hit, fault_env = tail_fault()
        start('initial')
        with path.open('xb', buffering=0) as f:
            assert f.write(data) == len(data)
            os.fsync(f.fileno())
            assert fallocate(f.fileno(), KEEP_SIZE, 4 * PAGE, 6 * PAGE) == 0, ctypes.get_errno()
            os.fdatasync(f.fileno())
        sync_dir()
        stop()

        def verify(contents, blocks):
            st = path.stat()
            assert (st.st_size, st.st_blocks) == (len(contents), blocks), (st.st_size, st.st_blocks, blocks)
            assert path.read_bytes() == contents

        start('fault', fault_env)
        with path.open('r+b', buffering=0) as f:
            before = os.fstat(f.fileno())
            arm.touch()
            try:
                try:
                    os.ftruncate(f.fileno(), PAGE)
                except OSError as error:
                    assert error.errno == errno.EIO and hit.exists(), error
                else:
                    raise AssertionError('shrink accepted an unreadable predecessor')
            finally:
                arm.unlink()
            after = os.fstat(f.fileno())
            assert (after.st_mtime_ns, after.st_ctime_ns) == (before.st_mtime_ns, before.st_ctime_ns)
            verify(data, 64)
            os.fdatasync(f.fileno())
        stop()
        start('shrink')
        verify(data, 64)
        with path.open('r+b', buffering=0) as f:
            os.ftruncate(f.fileno(), PAGE)
            verify(data[:PAGE], 8)
            os.fdatasync(f.fileno())
        stop()
        start('reopen-after-shrink')
        verify(data[:PAGE], 8)
        os.truncate(path, 8 * PAGE)
        verify(data[:PAGE].ljust(8 * PAGE, b'\x00'), 8)
        stop()
        print('failed shrink preserved charges; retry released the suffix, and regrowth preserved only the prefix',
              flush=True)

    def same_size_truncate():
        nonlocal owner
        cases = {'fd': 2 * PAGE, 'path': 2 * PAGE, 'empty-fd': 0, 'open-trunc': 0,
                 'buffered': 2 * PAGE, 'grow': 2 * PAGE}

        def verify(path, data, blocks):
            st = path.stat()
            assert (st.st_size, st.st_blocks) == (len(data), blocks), (
                path.name, st.st_size, st.st_blocks, blocks)
            assert path.read_bytes() == data, path.name

        start('reserve')
        for name, size in cases.items():
            path = mount / name
            data = hashlib.shake_256(name.encode()).digest(size)
            with path.open('xb', buffering=0) as f:
                assert f.write(data) == size
                os.fsync(f.fileno())
                assert fallocate(f.fileno(), KEEP_SIZE, 4 * PAGE, 6 * PAGE) == 0, ctypes.get_errno()
                os.fdatasync(f.fileno())
        sync_dir()
        stop()
        start('same-size')
        expected = {}
        for name, size in cases.items():
            path = mount / name
            data = hashlib.shake_256(name.encode()).digest(size)
            reserved_blocks = (size + 6 * PAGE) // 512
            verify(path, data, reserved_blocks)
            blocks = size // 512
            with path.open('r+b', buffering=0) as f:
                if name == 'path':
                    os.truncate(path, size)
                elif name == 'open-trunc':
                    os.close(os.open(path, os.O_WRONLY | os.O_TRUNC))
                elif name == 'grow':
                    # The same FUSE request must not execute a second size
                    # operation after it has already grown the file.
                    os.ftruncate(f.fileno(), 3 * PAGE)
                    data += bytes(PAGE)
                    blocks = reserved_blocks
                else:
                    if name == 'buffered':
                        patch = b'previously accepted overwrite'
                        assert os.pwrite(f.fileno(), patch, 0) == len(patch)
                        data = patch + data[len(patch):]
                    os.ftruncate(f.fileno(), size)
                os.fdatasync(f.fileno())
                verify(path, data, blocks)
            expected[path] = (data, blocks)
        owner.kill()
        assert owner.wait(timeout=10) == -signal.SIGKILL
        owner = None
        if os.path.ismount(mount):
            sp.run(['umount', mount], timeout=10, check=True)
        start('recover-after-owner-loss')
        for path, (data, blocks) in expected.items():
            verify(path, data, blocks)
        stop()
        print('same-size truncates released the reservations and kept the bytes after SIGKILL and reopen',
              flush=True)

    def ownership_or_mode_times(chown=False):
        failures = []
        expected = {}
        data = hashlib.shake_256(b'unchanged inode metadata').digest(PAGE)
        options = ('--options', 'noatime')
        label = 'chown' if chown else 'chmod'
        start(f'{label}-times', options=options)
        for operation, directory in (('fd', False), ('path', False), ('fd', True), ('path', True)):
            path = mount / f'{operation}-{directory}'
            if directory:
                path.mkdir(0o750)
            else:
                path.write_bytes(data)
                path.chmod(0o640)
            if chown:
                os.chown(path, 1234, 2345)
            mode = path.stat().st_mode & 0o7777
            fd = os.open(path, os.O_RDONLY | (os.O_DIRECTORY if directory else 0))
            try:
                os.fsync(fd)
                os.utime(fd, ns=(1_000_000_000, 2_000_000_000))
                target = fd if operation == 'fd' else path
                before = os.fstat(fd)
                if chown:
                    calls = ((os.chown, (before.st_uid, -1)),
                             (os.chown, (-1, before.st_gid)),
                             (os.chown, (before.st_uid, before.st_gid)))
                else:
                    calls = ((os.chmod, (mode,)),)
                for setter, args in calls:
                    time.sleep(.025)
                    setter(target, *args)
                    after = os.fstat(fd)
                    assert (after.st_mode, after.st_uid, after.st_gid,
                            after.st_atime_ns, after.st_mtime_ns) == (
                        before.st_mode, before.st_uid, before.st_gid,
                        before.st_atime_ns, before.st_mtime_ns), (path.name, args)
                    if after.st_ctime_ns <= before.st_ctime_ns:
                        failures.append((path.name, args, before.st_ctime_ns, after.st_ctime_ns))
                    before = after
                os.fsync(fd)
                expected[path] = (after.st_mode, after.st_uid, after.st_gid, after.st_atime_ns,
                                  after.st_mtime_ns, after.st_ctime_ns)
            finally:
                os.close(fd)
        stop()
        start(f'reopen-after-{label}', options=options)
        for path, want in expected.items():
            st = path.stat()
            assert (st.st_mode, st.st_uid, st.st_gid, st.st_atime_ns, st.st_mtime_ns,
                    st.st_ctime_ns) == want, path.name
            if path.is_file():
                assert path.read_bytes() == data
        stop()
        assert not failures, failures
        print(f'{label} of existing metadata advanced only ctime by path and descriptor', flush=True)

    def current_append_flag():
        failures = []
        for writeback in (False, True):
            phase = f'append-{writeback}'
            options = ('--options', 'noatime') + (('--writeback-cache',) if writeback else ())
            start(phase, options=options)
            expected = {}
            for opened_append in (False, True):
                path = mount / f'{phase}-{opened_append}'
                path.write_bytes(b'abcdefgh')
                flags = os.O_RDWR | (os.O_APPEND if opened_append else 0)
                fd = os.open(path, flags)
                try:
                    for append, byte, want in ((True, b'I', b'abcdefghI'),
                                                (False, b'J', b'aJcdefghI'),
                                                (True, b'K', b'aJcdefghIK')):
                        current = fcntl.fcntl(fd, fcntl.F_GETFL)
                        current = (current | os.O_APPEND) if append else (current & ~os.O_APPEND)
                        fcntl.fcntl(fd, fcntl.F_SETFL, current)
                        assert bool(fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_APPEND) == append
                        assert os.pwrite(fd, byte, 1) == 1
                        os.fsync(fd)
                        got = os.pread(fd, 32, 0)
                        if got != want:
                            failures.append((path.name, append, got, want))
                    expected[path] = want
                finally:
                    os.close(fd)
            stop()
            start(f'reopen-{phase}', options=options)
            for path, want in expected.items():
                got = path.read_bytes()
                if got != want:
                    failures.append((path.name, 'reopen', got, want))
            stop()
        assert not failures, failures
        print('writes honored current O_APPEND and exact bytes survived reopen', flush=True)

    def negative_timestamps(signed_boundary=False):
        payload = b'pre-epoch-timestamp-witness'
        if signed_boundary:
            lowest = -(1 << 63)
            expected = {
                'file': (lowest, lowest + 1),
                'directory': (-9_223_372_036_000_000_001, -9_223_372_036_000_000_000),
            }
        else:
            expected = {
                'file': (-315_619_198_876_543_211, -157_766_399_123_456_789),
                'directory': (-631_151_999_222_333_444, -473_385_599_777_666_555),
            }
        file_path = mount / 'negative-file'
        dir_path = mount / 'negative-directory'

        def check(phase):
            file_stat = os.stat(file_path)
            dir_stat = os.stat(dir_path)
            for name, observed in (('file', file_stat), ('directory', dir_stat)):
                atime, mtime = expected[name]
                assert observed.st_atime_ns == atime, (phase, name, 'atime', observed.st_atime_ns)
                assert observed.st_mtime_ns == mtime, (phase, name, 'mtime', observed.st_mtime_ns)
                assert observed.st_ctime_ns > 0, (phase, name, 'ctime', observed.st_ctime_ns)
            assert file_path.read_bytes() == payload, (phase, 'bytes')
            print(f'{phase}: exact negative file and directory timestamps', flush=True)

        start('negative-timestamps-create', options=('--options', 'noatime'))
        file_path.write_bytes(payload)
        dir_path.mkdir()
        os.utime(file_path, ns=expected['file'])
        os.utime(dir_path, ns=expected['directory'])
        with file_path.open('rb', buffering=0) as source:
            os.fsync(source.fileno())
        sync_dir()
        check('live')
        stop()

        start('negative-timestamps-readonly',
              options=('--read-only', '--options', 'noatime'))
        assert os.statvfs(mount).f_flag & os.ST_RDONLY
        check('reopened')
        stop()

    def readonly_mounted_devices():
        null = mount / 'null'
        zero = mount / 'zero'
        devices = ((null, os.makedev(1, 3)), (zero, os.makedev(1, 5)))

        def check_metadata(phase):
            for path, device in devices:
                observed = os.lstat(path)
                assert stat.S_ISCHR(observed.st_mode), (phase, path.name, oct(observed.st_mode))
                assert stat.S_IMODE(observed.st_mode) == 0o666, (phase, path.name,
                                                                  oct(observed.st_mode))
                assert observed.st_rdev == device, (phase, path.name,
                                                      os.major(observed.st_rdev),
                                                      os.minor(observed.st_rdev))

        start('readonly-device-create', options=('--options', 'noatime,dev'))
        for path, device in devices:
            os.mknod(path, stat.S_IFCHR | 0o600, device)
            os.chmod(path, 0o666)
        check_metadata('created')
        sync_dir()
        stop()

        start('readonly-device-use', options=('--read-only', '--options', 'noatime,dev'))
        check_metadata('read-only')
        assert os.statvfs(mount).f_flag & os.ST_RDONLY
        try:
            fd = os.open(mount / 'ordinary-create', os.O_CREAT | os.O_WRONLY, 0o600)
        except OSError as error:
            assert error.errno == errno.EROFS, ('ordinary-create', error.errno)
        else:
            os.close(fd)
            raise AssertionError('read-only mount created an ordinary file')

        fd = os.open(null, os.O_RDWR)
        try:
            assert os.pwrite(fd, b'fred', 0) == 4
            assert os.pread(fd, 4, 0) == b''
        finally:
            os.close(fd)
        fd = os.open(zero, os.O_RDWR)
        try:
            assert os.pread(fd, 512, 0) == bytes(512)
        finally:
            os.close(fd)
        for flags in (os.O_WRONLY | os.O_TRUNC, os.O_WRONLY | os.O_APPEND):
            fd = os.open(null, flags)
            try:
                assert os.write(fd, b'foo\n') == 4
            finally:
                os.close(fd)
        check_metadata('read-only-after-io')
        stop()
        print('read-only filesystem allowed null/zero device I/O and refused ordinary create',
              flush=True)

    def mounted_character_device():
        path = mount / 'null'
        device = os.makedev(1, 3)

        def check_metadata(phase):
            observed = os.lstat(path)
            assert stat.S_ISCHR(observed.st_mode), (phase, oct(observed.st_mode))
            assert stat.S_IMODE(observed.st_mode) == 0o666, (phase, oct(observed.st_mode))
            assert observed.st_rdev == device, (phase, os.major(observed.st_rdev),
                                                  os.minor(observed.st_rdev))

        def use_device(phase):
            fd = os.open(path, os.O_RDWR)
            try:
                assert os.write(fd, b'fred\n') == 5, phase
                assert os.read(fd, 1) == b'', phase
            finally:
                os.close(fd)

        start('character-device-create', options=('--options', 'noatime,dev'))
        os.mknod(path, stat.S_IFCHR | 0o600, device)
        os.chmod(path, 0o666)
        check_metadata('created')
        use_device('created')
        sync_dir()
        stop()

        start('character-device-reopen', options=('--options', 'noatime,dev'))
        check_metadata('reopened')
        use_device('reopened')
        stop()

        start('character-device-nodev', options=('--options', 'noatime,nodev'))
        check_metadata('nodev')
        try:
            fd = os.open(path, os.O_WRONLY)
        except OSError as error:
            assert error.errno in (errno.EACCES, errno.EPERM), ('nodev', error.errno)
        else:
            os.close(fd)
            raise AssertionError('nodev opened character device')
        stop()
        print('character device 1:3 worked after dev reopen and nodev refused open', flush=True)

    def regular_file_readiness():
        mismatches = []
        payload = b'poll-readiness-witness'
        for label in ('strict', 'writeback'):
            options = ('--coherency', label, '--options', 'noatime')
            if label == 'writeback':
                options += ('--writeback-cache',)
            path = mount / f'{label}-readiness'
            start(f'{label}-readiness', options=options)
            with path.open('xb') as writer:
                writer.write(payload)
                writer.flush()
                os.fsync(writer.fileno())
            sync_dir()
            mismatches += check_regular_file_readiness(
                path, label, (os.O_RDONLY, os.O_WRONLY, os.O_RDWR))
            stop()
            start(f'{label}-readiness-reopened', options=options + ('--read-only',))
            assert os.statvfs(path).f_flag & os.ST_RDONLY
            mismatches += check_regular_file_readiness(path, f'{label}-reopened', (os.O_RDONLY,))
            assert path.read_bytes() == payload
            stop()
        assert not mismatches, mismatches

    def advisory_lock_families():
        def lock(fd, family):
            if family == 'flock':
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            else:
                fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB, 4096)

        child = """
import errno, fcntl, os, sys
fd = os.open(sys.argv[1], os.O_RDWR)
try:
    if sys.argv[2] == 'flock':
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    else:
        fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB, 4096)
except OSError as error:
    if error.errno not in (errno.EACCES, errno.EAGAIN):
        raise
    print('blocked')
else:
    print('granted')
finally:
    os.close(fd)
"""

        def probe(path, family, expect, phase):
            got = sp.check_output([sys.executable, '-B', '-c', child, path, family],
                                  text=True, timeout=10).strip()
            print(f'{phase}: {family} {got} (expected {expect})', flush=True)
            if got != expect:
                mismatches.append((phase, family, got, expect))

        mismatches = []
        for label in ('strict', 'writeback'):
            options = ('--coherency', label, '--options', 'noatime')
            if label == 'writeback':
                options += ('--writeback-cache',)
            path = mount / f'{label}-advisory-locks'
            start(f'{label}-advisory-locks', options=options)
            with path.open('xb') as writer:
                writer.write(b'advisory-lock-witness')
                writer.flush()
                os.fsync(writer.fileno())
            sync_dir()
            for family, other in (('flock', 'record'), ('record', 'flock')):
                with path.open('r+b') as holder:
                    fd = holder.fileno()
                    lock(fd, family)
                    probe(path, other, 'granted', f'{label}:{family}-held')
                    probe(path, family, 'blocked', f'{label}:{family}-held')
                    # flock belongs to the shared open description. POSIX
                    # locks belong to the process and any close releases them.
                    os.close(os.dup(fd))
                    probe(path, family, 'blocked' if family == 'flock' else 'granted',
                          f'{label}:{family}-dup-closed')
                probe(path, family, 'granted', f'{label}:{family}-closed')
            assert path.read_bytes() == b'advisory-lock-witness'
            stop()
        assert not mismatches, mismatches

    def direct_truncate_eof():
        chunk = 65536
        original = b'c' * chunk
        new_tail = b'A' * chunk
        expected = b'c' + bytes(chunk - 1) + new_tail
        assert chunk % mmap.PAGESIZE == 0

        def verify(path, direct_fd, aligned, phase):
            st = os.fstat(direct_fd)
            assert st.st_size == len(expected), (phase, st.st_size)
            n = os.preadv(direct_fd, [aligned], 0)
            assert n == len(expected), (phase, 'direct length', n)
            assert aligned[:] == expected, (phase, 'direct bytes')
            assert os.preadv(direct_fd, [aligned], len(expected)) == 0, (phase, 'direct EOF')
            assert path.read_bytes() == expected, (phase, 'buffered bytes or EOF')
            print(f'{phase}: exact {n} bytes and EOF in both read modes', flush=True)

        for label in ('strict', 'writeback'):
            options = ('--coherency', label, '--options', 'noatime')
            if label == 'writeback':
                options += ('--writeback-cache',)
            path = mount / f'{label}-direct-truncate-eof'
            start(f'{label}-direct-truncate-initial', options=options)
            with mmap.mmap(-1, 2 * chunk) as aligned:
                fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR | os.O_DIRECT, 0o600)
                try:
                    with memoryview(aligned)[:chunk] as source:
                        source[:] = original
                        assert os.pwrite(fd, source, 0) == chunk
                        assert path.read_bytes() == original
                        os.ftruncate(fd, 1)
                        assert path.read_bytes() == b'c'
                        source[:] = new_tail
                        assert os.pwrite(fd, source, chunk) == chunk
                    verify(path, fd, aligned, f'{label}-live')
                    os.fsync(fd)
                finally:
                    os.close(fd)
                sync_dir()
                stop()
                start(f'{label}-direct-truncate-readonly', options=options + ('--read-only',))
                fd = os.open(path, os.O_RDONLY | os.O_DIRECT)
                try:
                    assert os.fstatvfs(fd).f_flag & os.ST_RDONLY
                    verify(path, fd, aligned, f'{label}-reopened')
                finally:
                    os.close(fd)
                stop()

    def current_direct_flag():
        failures = []
        for writeback in (False, True):
            phase = f'direct-{writeback}'
            options = ('--options', 'noatime') + (('--writeback-cache',) if writeback else ())
            start(phase, options=options)
            readback = {}
            for opened_direct in (False, True):
                path = mount / f'{phase}-{opened_direct}'
                expected = bytearray(b'A' * (2 * PAGE))
                path.write_bytes(expected)
                fd = os.open(path, os.O_RDWR | (os.O_DIRECT if opened_direct else 0))
                try:
                    with mmap.mmap(-1, PAGE) as aligned:
                        for direct, off, byte in ((True, 1, b'B'), (False, 1, b'C'),
                                                  (True, PAGE, b'D'), (True, 1, b'E')):
                            flags = fcntl.fcntl(fd, fcntl.F_GETFL)
                            flags = flags | os.O_DIRECT if direct else flags & ~os.O_DIRECT
                            fcntl.fcntl(fd, fcntl.F_SETFL, flags)
                            assert bool(fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_DIRECT) == direct
                            aligned[:] = byte * PAGE
                            want = -errno.EINVAL if direct and off == 1 else PAGE
                            try:
                                got = os.pwrite(fd, aligned, off)
                            except OSError as error:
                                got = -error.errno
                            if got != want:
                                failures.append((path.name, direct, off, got, want))
                            if want == PAGE:
                                expected[off:off + PAGE] = aligned[:]
                            os.fsync(fd)
                            if path.read_bytes() != expected:
                                failures.append((path.name, direct, off, 'bytes'))
                finally:
                    os.close(fd)
                readback[path] = bytes(expected)
            stop()
            start(f'reopen-{phase}', options=options)
            for path, want in readback.items():
                if path.read_bytes() != want:
                    failures.append((path.name, 'reopen bytes'))
            stop()
        assert not failures, failures
        print('writes honored current O_DIRECT and exact bytes survived reopen', flush=True)

    def current_direct_read_flag():
        failures = []
        data = bytes(range(251)) * ((2 * PAGE + 250) // 251)
        data = data[:2 * PAGE]
        path = mount / 'direct-read'
        options = ('--options', 'noatime')
        start('seed-direct-read', options=options)
        with path.open('xb') as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        sync_dir()
        stop()
        for phase, extra in (('normal', ()), ('writeback', ('--writeback-cache',)),
                             ('readonly', ('--read-only',))):
            start(f'direct-read-{phase}', options=options + extra)
            for opened_direct in (False, True):
                fd = os.open(path, os.O_RDONLY | (os.O_DIRECT if opened_direct else 0))
                try:
                    with mmap.mmap(-1, PAGE) as aligned:
                        for direct, off in ((True, 1), (False, 1), (True, PAGE), (True, 1)):
                            flags = fcntl.fcntl(fd, fcntl.F_GETFL)
                            flags = flags | os.O_DIRECT if direct else flags & ~os.O_DIRECT
                            fcntl.fcntl(fd, fcntl.F_SETFL, flags)
                            assert bool(fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_DIRECT) == direct
                            aligned[:] = b'\xFF' * PAGE
                            want = -errno.EINVAL if direct and off == 1 else PAGE
                            try:
                                got = os.preadv(fd, [aligned], off)
                            except OSError as error:
                                got = -error.errno
                            if got != want:
                                failures.append((phase, opened_direct, direct, off, got, want))
                            elif got == PAGE and aligned[:] != data[off:off + PAGE]:
                                failures.append((phase, opened_direct, direct, off, 'bytes'))
                            elif got == -errno.EINVAL and aligned[:] != b'\xFF' * PAGE:
                                failures.append((phase, opened_direct, direct, off, 'refusal wrote buffer'))
                finally:
                    os.close(fd)
            stop()
        assert not failures, failures
        print('reads honored current O_DIRECT on writable and read-only mounts', flush=True)

    def equal_timestamp_updates():
        class Timespec(ctypes.Structure):
            _fields_ = [('sec', ctypes.c_long), ('nsec', ctypes.c_long)]

        libc = ctypes.CDLL(None, use_errno=True)
        libc.utimensat.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.POINTER(Timespec), ctypes.c_int]
        libc.futimens.argtypes = [ctypes.c_int, ctypes.POINTER(Timespec)]
        omit = (1 << 30) - 2
        atime, mtime = (1, 123_456_789), (2, 987_654_321)
        options = ('--options', 'noatime')
        data = hashlib.shake_256(b'equal timestamp updates').digest(PAGE)
        failures = []
        for writeback in (False, True):
            phase = f'equal-timestamps-{writeback}'
            policy = options + (('--writeback-cache',) if writeback else ())
            start(phase, options=policy)
            expected = {}
            for operation, directory in (('fd', False), ('path', False), ('fd', True), ('path', True)):
                path = mount / f'{phase}-{operation}-{directory}'
                if directory:
                    path.mkdir()
                else:
                    path.write_bytes(data)
                fd = os.open(path, os.O_RDONLY | (os.O_DIRECTORY if directory else 0))
                try:
                    os.fsync(fd)
                    os.utime(fd, ns=(1_123_456_789, 2_987_654_321))
                    before = os.fstat(fd)
                    assert (before.st_atime_ns, before.st_mtime_ns) == (1_123_456_789, 2_987_654_321)
                    for label, a, m in (('both', atime, mtime), ('atime', atime, (0, omit)),
                                        ('mtime', (0, omit), mtime), ('omit', (0, omit), (0, omit))):
                        times = (Timespec * 2)(Timespec(*a), Timespec(*m))
                        time.sleep(.025)
                        rc = (libc.futimens(fd, times) if operation == 'fd' else
                              libc.utimensat(-100, os.fsencode(path), times, 0))
                        assert rc == 0, (path.name, label, ctypes.get_errno())
                        after = os.fstat(fd)
                        assert (after.st_atime_ns, after.st_mtime_ns) == (before.st_atime_ns, before.st_mtime_ns)
                        if label == 'omit':
                            assert after.st_ctime_ns == before.st_ctime_ns, path.name
                        elif after.st_ctime_ns <= before.st_ctime_ns:
                            failures.append((path.name, label))
                        before = after
                    os.fsync(fd)
                    expected[path] = (after.st_atime_ns, after.st_mtime_ns, after.st_ctime_ns)
                finally:
                    os.close(fd)
            stop()
            start(f'reopen-{phase}', options=policy)
            for path, want in expected.items():
                st = path.stat()
                assert (st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns) == want, path.name
                if path.is_file():
                    assert path.read_bytes() == data
            stop()
        assert not failures, failures
        print('equal explicit timestamp updates advanced only ctime; both-omit kept all timestamps', flush=True)

    def truncate_times(change_size=False):
        # (operation, old EOF in pages, new EOF in pages, reserve the suffix)
        cases = (
            (('fd-shrink', 2, 1, True), ('path-shrink', 2, 1, True),
             ('fd-grow', 2, 3, True), ('path-grow', 2, 3, True),
             ('open-trunc', 2, 0, True), ('buffered-shrink', 2, 1, False),
             ('buffered-grow', 2, 3, False)) if change_size else
            (('fd', 2, 2, True), ('path', 2, 2, True),
             ('empty-fd', 0, 0, True), ('open-trunc', 0, 0, True),
             ('fd-unreserved', 2, 2, False), ('open-trunc-unreserved', 0, 0, False))
        )

        def metadata(st):
            return st.st_size, st.st_blocks, st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns

        start('truncate-times')
        expected = {}
        failures = []
        for label, old_pages, new_pages, reserve in cases:
            size, new_size = old_pages * PAGE, new_pages * PAGE
            path = mount / label
            data = hashlib.shake_256(label.encode()).digest(size)
            with path.open('x+b', buffering=0) as f:
                fd = f.fileno()
                assert f.write(data) == size
                if reserve:
                    assert fallocate(fd, KEEP_SIZE, 4 * PAGE, 6 * PAGE) == 0, ctypes.get_errno()
                os.utime(fd, ns=(1_000_000_000, 1_000_000_000))
                os.fsync(fd)
                if label.startswith('buffered'):
                    patch = b'previously accepted overwrite'
                    assert os.pwrite(fd, patch, 0) == len(patch)
                    data = patch + data[len(patch):]
                    # The prior write also updates mtime. Do not compare two
                    # operations at the same tick of the carrier's clock.
                    time.sleep(.025)
                before = metadata(os.fstat(fd))
                if label.startswith('path'):
                    os.truncate(path, new_size)
                elif label.startswith('open-trunc'):
                    os.close(os.open(path, os.O_WRONLY | os.O_TRUNC))
                else:
                    os.ftruncate(fd, new_size)
                after = metadata(os.fstat(fd))
                blocks = before[1] if new_size > size else new_size // 512
                assert after[:3] == (new_size, blocks, before[2]), (label, before, after)
                if after[3] <= before[3] or after[4] <= before[4]:
                    failures.append((label, before[3:], after[3:]))
                os.fsync(fd)
                expected[path] = (after, data[:new_size].ljust(new_size, b'\x00'))
        assert not failures, failures
        sync_dir()
        stop()
        start('reopen-after-truncate-times')
        for path, (after, data) in expected.items():
            assert metadata(path.stat()) == after, path.name
            assert path.read_bytes() == data, path.name
        stop()
        print('truncation advanced mtime and ctime without changing atime', flush=True)

    def tail_fault():
        so, arm, hit = (row / key for key in ('fail-tail.so', 'arm', 'hit'))
        sp.run(['cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', '-o',
                so, Path(__file__).with_name('fail-tail.c'), '-ldl'], check=True, timeout=30)
        return arm, hit, {'LD_PRELOAD': str(so), 'TIDEFS_TEST_ALLOCATE_ARM': str(arm),
                          'TIDEFS_TEST_ALLOCATE_HIT': str(hit)}

    def relatime_noatime_lifecycle():
        failures = []
        observations = {}
        read_controls = {}
        stamp = 1_000_000_000
        data = b'R' * PAGE
        for writeback in (False, True):
            suffix = 'writeback' if writeback else 'buffered'
            options = ('--options', 'relatime') + (('--writeback-cache',) if writeback else ())
            start('relatime-' + suffix, options=options)
            for stage in ('open', 'close'):
                path = mount / (suffix + '-' + stage)
                with path.open('xb', buffering=0) as writer:
                    fd = None
                    try:
                        if stage == 'close':
                            # Take the unread handle before the write, so
                            # only its release can consume the pending hint.
                            fd = os.open(path, os.O_RDONLY | os.O_NOATIME)
                        assert writer.write(data) == len(data)
                        writer.flush()
                        os.fsync(writer.fileno())
                        os.utime(writer.fileno(), ns=(stamp, stamp))
                        os.fsync(writer.fileno())
                        before = os.fstat(writer.fileno())
                        if stage == 'open':
                            fd = os.open(path, os.O_RDONLY | os.O_NOATIME)
                            after = os.fstat(fd)
                            if after.st_atime_ns != stamp:
                                failures.append((path.name, 'live', after.st_atime_ns))
                    finally:
                        if fd is not None:
                            os.close(fd)
                    observations[path] = (stamp, before.st_mtime_ns, before.st_ctime_ns)
            path = mount / (suffix + '-observed-read')
            with path.open('xb', buffering=0) as writer, path.open('rb', buffering=0) as reader:
                assert writer.write(data) == len(data)
                os.fsync(writer.fileno())
                os.utime(writer.fileno(), ns=(stamp, stamp))
                os.fsync(writer.fileno())
                before = os.fstat(reader.fileno())
                os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_DONTNEED)
                assert reader.read() == data
                after = os.fstat(reader.fileno())
                assert after.st_atime_ns > stamp
                assert (after.st_mtime_ns, after.st_ctime_ns) == (before.st_mtime_ns, before.st_ctime_ns)
                os.fsync(reader.fileno())
                read_controls[path] = (before.st_mtime_ns, before.st_ctime_ns)
            stop()
        start('reopen-after-relatime', options=('--options', 'noatime'))
        for path, want in observations.items():
            st = path.stat()
            got = (st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns)
            if got != want:
                failures.append((path.name, 'reopen', got, want))
            assert path.read_bytes() == data
        for path, want in read_controls.items():
            st = path.stat()
            # Existing writeback release may refresh the ordinary reader's
            # atime. This control only requires the read to remain recorded.
            assert st.st_atime_ns > stamp and (st.st_mtime_ns, st.st_ctime_ns) == want
            assert path.read_bytes() == data
        stop()
        assert not failures, failures
        print('unread O_NOATIME handles preserved exact timestamps on relatime open and close', flush=True)

    def relatime_noatime_read():
        failures = []
        observations = {}
        stamp = 1_000_000_000
        data = hashlib.shake_256(b'observed relatime read').digest(PAGE)
        for writeback in (False, True):
            suffix = 'writeback' if writeback else 'buffered'
            options = ('--options', 'relatime') + (('--writeback-cache',) if writeback else ())
            start('relatime-read-' + suffix, options=options)
            path = mount / suffix
            with path.open('xb', buffering=0) as writer:
                fd = os.open(path, os.O_RDONLY | os.O_NOATIME)
                try:
                    flags = fcntl.fcntl(fd, fcntl.F_GETFL)
                    assert flags & os.O_NOATIME
                    for suppress in (True, False, True):
                        current_flags = flags if suppress else flags & ~os.O_NOATIME
                        fcntl.fcntl(fd, fcntl.F_SETFL, current_flags)
                        assert bool(fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_NOATIME) == suppress
                        assert os.pwrite(writer.fileno(), data, 0) == len(data)
                        os.fsync(writer.fileno())
                        os.utime(writer.fileno(), ns=(stamp, stamp))
                        os.fsync(writer.fileno())
                        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
                        before = os.fstat(fd)
                        assert before.st_atime_ns == stamp
                        assert os.pread(fd, PAGE, 0) == data
                        after = os.fstat(fd)
                        assert (after.st_mtime_ns, after.st_ctime_ns) == (before.st_mtime_ns, before.st_ctime_ns)
                        correct = after.st_atime_ns == stamp if suppress else after.st_atime_ns > stamp
                        if not correct:
                            failures.append((suffix, suppress, after.st_atime_ns))
                    os.fsync(fd)
                    observations[path] = (stamp, after.st_mtime_ns, after.st_ctime_ns)
                finally:
                    os.close(fd)
            stop()
        start('reopen-after-relatime-reads', options=('--options', 'noatime'))
        for path, want in observations.items():
            st = path.stat()
            got = (st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns)
            if got != want:
                failures.append((path.name, 'reopen', got, want))
            assert path.read_bytes() == data
        stop()
        assert not failures, failures
        print('observed relatime reads used current O_NOATIME flags with writeback on and off', flush=True)

    def partial_copy_append():
        failures = []
        expected = {}
        for writeback in (False, True):
            phase = f'copy-append-{writeback}'
            options = ('--options', 'noatime') + (('--writeback-cache',) if writeback else ())
            start(phase, options=options)
            live_failures, live_expected = check_partial_copy_append(mount, phase)
            failures.extend(live_failures)
            expected.update(live_expected)
            sync_dir()
            stop()
        start('reopen-after-copy-append', options=('--options', 'noatime'))
        for path, want in expected.items():
            if path.read_bytes() != want:
                failures.append((path.name, 'reopen bytes or EOF'))
        stop()
        assert not failures, failures
        print('partial copies used current O_APPEND without appending or touching a replacement', flush=True)

    def partial_copy_atime():
        failures = []
        observations = {}
        options = ('--options', 'strictatime')
        start('partial-copy-atime', options=options)
        # Keep the hole outside the materialized content chunk, not merely
        # in zero bytes belonging to the chunk that holds the data.
        eof = 3 * MIB
        for label, offset, expected in (
            ('data', PAGE, b'D' * PAGE), ('hole', 2 * MIB, bytes(PAGE)), ('eof', eof, b''),
        ):
            for noatime in (False, True):
                name = f'{label}-{noatime}'
                source, target = mount / name, mount / (name + '-target')
                with source.open('x+b', buffering=0) as f:
                    assert f.write(b'D' * (2 * PAGE)) == 2 * PAGE
                    os.ftruncate(f.fileno(), eof)
                    os.utime(f.fileno(), ns=(1_000_000_000, 1_000_000_000))
                    os.fsync(f.fileno())
                before = source.stat()
                fd = os.open(source, os.O_RDONLY | (os.O_NOATIME if noatime else 0))
                try:
                    if label == 'hole':
                        assert os.lseek(fd, offset, os.SEEK_HOLE) == offset
                    with target.open('x+b', buffering=0) as dst:
                        assert os.copy_file_range(fd, dst.fileno(), PAGE, offset, PAGE) == len(expected)
                        assert os.pread(dst.fileno(), PAGE, PAGE) == expected
                        if label == 'hole':
                            assert os.fstat(dst.fileno()).st_blocks == 0
                        os.fdatasync(dst.fileno())
                    after = os.fstat(fd)
                    assert (after.st_mtime_ns, after.st_ctime_ns) == (before.st_mtime_ns, before.st_ctime_ns), name
                    advance = not noatime and bool(expected)
                    os.fsync(fd)
                    observations[source] = (name, before.st_atime_ns, advance, after.st_atime_ns)
                finally:
                    os.close(fd)
        stop()
        start('reopen-after-copy-atime', options=options)
        for path, (name, before, advance, live) in observations.items():
            reopened = path.stat().st_atime_ns
            correct = reopened > before if advance else reopened == before
            if not correct or reopened != live:
                failures.append((name, before, live, reopened))
        stop()
        assert not failures, failures
        print('partial data and hole copies honored source O_NOATIME; EOF copies left atime unchanged', flush=True)

    def whole_copy_atime():
        def times(st):
            return st.st_atime_ns, st.st_mtime_ns, st.st_ctime_ns

        anchor = 1_000_000_000
        failures = []
        for profile in ('strict', 'writeback'):
            options = ('--coherency', profile, '--options', 'strictatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            start(f'whole-copy-{profile}', options=options)
            observations = []
            for label in ('dense', 'sparse', 'offset', 'hole'):
                prefix = hashlib.shake_256(label.encode()).digest(256 * 1024 if label == 'dense' else PAGE)
                eof = len(prefix) if label == 'dense' else 3 * MIB
                data = (b'' if label == 'hole' else prefix).ljust(eof, b'\0')
                offset = PAGE // 2 if label == 'offset' else 0
                for noatime in (False, True):
                    name = f'{profile}-{label}-{noatime}'
                    source, target = mount / name, mount / f'{name}-target'
                    with source.open('x+b', buffering=0) as f:
                        if label != 'hole':
                            assert f.write(prefix) == len(prefix)
                        f.truncate(eof)
                        os.fsync(f.fileno())
                    os.utime(source, ns=(anchor, 2 * anchor))
                    with target.open('x+b', buffering=0) as dst:
                        fd = os.open(source, os.O_RDONLY | (os.O_NOATIME if noatime else 0))
                        try:
                            before = os.fstat(fd)
                            assert before.st_atime_ns == anchor, (name, times(before))
                            if label in ('sparse', 'hole'):
                                assert os.lseek(fd, MIB, os.SEEK_HOLE) == MIB
                            assert os.copy_file_range(fd, dst.fileno(), eof - offset, offset, 0) == eof - offset
                            after = os.fstat(fd)
                            assert times(after)[1:] == times(before)[1:], name
                            assert dst.read() == data[offset:], name
                            os.fsync(dst.fileno())
                            os.fsync(fd)
                            observations.append((source, target, after, os.fstat(dst.fileno()), data, offset))
                            atime = after.st_atime_ns
                            print(f'{name}: source atime {anchor} -> {atime}', flush=True)
                            if (atime != anchor if noatime else atime <= anchor):
                                failures.append((name, 'source atime', atime))
                        finally:
                            os.close(fd)
            sync_dir()
            owner.kill()
            assert owner.wait(timeout=10) == -signal.SIGKILL
            sp.run(['fusermount3', '-u', mount], check=True, timeout=10)
            start(f'whole-copy-cold-{profile}', options=('--read-only', '--options', 'noatime'))
            mount_opts = sp.check_output(['findmnt', '-rn', '-M', mount, '-o', 'OPTIONS'],
                                         text=True, timeout=5).strip().split(',')
            assert 'ro' in mount_opts
            for source, target, live_src, live_dst, data, offset in observations:
                cold_src, cold_dst = source.stat(), target.stat()
                assert times(cold_src) == times(live_src), source.name
                assert cold_src.st_ino == live_src.st_ino and cold_dst.st_ino == live_dst.st_ino
                assert source.read_bytes() == data and target.read_bytes() == data[offset:], source.name
            stop()
            print(f'{profile}: recovered all eight source timestamps, identities, and copied images', flush=True)
        assert not failures, failures
        print('FUSE-WHOLE-COPY-ATIME-PASS', flush=True)

    def partial_hole_copy():
        arm, hit, preload = tail_fault()
        fault_env = {'LD_PRELOAD': preload['LD_PRELOAD'], 'TIDEFS_TEST_HOLE_COPY_ARM': str(arm),
                     'TIDEFS_TEST_HOLE_COPY_HIT': str(hit)}
        witness = b'tidefs:partial-hole-copy:retained-prefix'
        data = witness + hashlib.shake_256(b'partial hole copy').digest(2 * PAGE - len(witness))
        source, target = mount / 'source', mount / 'target'

        def verify(contents, blocks):
            st = target.stat()
            assert (st.st_size, st.st_blocks) == (len(contents), blocks), (
                st.st_size, st.st_blocks, len(contents), blocks)
            assert target.read_bytes() == contents

        def copy():
            with source.open('rb', buffering=0) as src, target.open('r+b', buffering=0) as dst:
                assert os.copy_file_range(src.fileno(), dst.fileno(), 3 * PAGE, PAGE, PAGE) == 3 * PAGE
                os.fdatasync(dst.fileno())

        start('initial')
        with source.open('xb', buffering=0) as f:
            os.ftruncate(f.fileno(), 8 * PAGE)
            os.fsync(f.fileno())
        with target.open('xb', buffering=0) as f:
            assert f.write(data) == len(data)
            assert fallocate(f.fileno(), KEEP_SIZE, 3 * PAGE, 3 * PAGE) == 0, ctypes.get_errno()
            os.fsync(f.fileno())
        sync_dir()
        stop()
        start('fault', fault_env)
        verify(data, 40)
        arm.touch()
        try:
            copy()
        except OSError as exc:
            assert exc.errno == errno.EIO, exc
        else:
            raise AssertionError('copy accepted the refused replacement chunk')
        finally:
            arm.unlink()
        assert hit.is_file(), 'copy did not hit the exact replacement chunk fault'
        verify(data, 40)
        stop()
        start('retry')
        verify(data, 40)
        copy()
        expected = data[:PAGE] + bytes(3 * PAGE)
        verify(expected, 24)
        stop()
        start('reopen-after-copy')
        verify(expected, 24)
        assert source.stat().st_blocks == 0 and source.read_bytes() == bytes(8 * PAGE)
        stop()
        print('refused hole copy preserved destination; retry grew it and released only the copied allocation',
              flush=True)

    def unlinked_hole_copy(unlink_destination=False):
        source, target = mount / 'source', mount / 'target'
        unlinked = target if unlink_destination else source
        data = hashlib.shake_256(b'destination before unlinked hole copy').digest(2 * PAGE)
        expected = data[:PAGE] + bytes(3 * PAGE)
        replacement = b'R' * (8 * PAGE)
        original_tail = b'S' * PAGE
        tail_offset = 2 * MIB

        def verify_destination(fd):
            st = os.fstat(fd)
            assert (st.st_size, st.st_blocks) == (4 * PAGE, 24), (st.st_size, st.st_blocks)
            assert os.pread(fd, len(expected) + PAGE, 0) == expected

        start('initial')
        with source.open('x+b', buffering=0) as src, target.open('x+b', buffering=0) as dst:
            assert os.pwrite(src.fileno(), original_tail, tail_offset) == PAGE
            os.fsync(src.fileno())
            assert dst.write(data) == len(data)
            assert fallocate(dst.fileno(), KEEP_SIZE, 3 * PAGE, 3 * PAGE) == 0, ctypes.get_errno()
            os.fsync(dst.fileno())
            assert os.fstat(dst.fileno()).st_blocks == 40

            unlinked_fd = dst.fileno() if unlink_destination else src.fileno()
            unlinked.unlink()
            with unlinked.open('xb', buffering=0) as new:
                assert new.write(replacement) == len(replacement)
                os.fsync(new.fileno())
            assert os.fstat(unlinked_fd).st_nlink == 0
            assert os.fstat(unlinked_fd).st_ino != unlinked.stat().st_ino
            assert os.pread(src.fileno(), PAGE, tail_offset) == original_tail
            assert os.copy_file_range(src.fileno(), dst.fileno(), 3 * PAGE, PAGE, PAGE) == 3 * PAGE
            os.fdatasync(dst.fileno())
            verify_destination(dst.fileno())
            assert unlinked.read_bytes() == replacement
            assert os.pread(src.fileno(), PAGE, tail_offset) == original_tail
        sync_dir()
        stop()
        start('reopen-after-unlinked-copy')
        assert unlinked.read_bytes() == replacement
        if unlink_destination:
            with source.open('rb', buffering=0) as src:
                assert os.pread(src.fileno(), PAGE, tail_offset) == original_tail
        else:
            with target.open('rb', buffering=0) as dst:
                verify_destination(dst.fileno())
        stop()
        print(f'partial hole copy kept the open {unlinked.name} identity and sparse allocation; '
              'the replacement file survived reopen unchanged', flush=True)

    def punch_fault():
        data = TAIL_WITNESS + hashlib.shake_256(b'crossing punch boundary').digest(2 * PAGE - len(TAIL_WITNESS))
        arm, hit, fault_env = tail_fault()
        target = mount / 'target'
        start('initial')
        with target.open('xb', buffering=0) as f:
            assert f.write(data) == len(data)
            assert fallocate(f.fileno(), KEEP_SIZE, 2 * PAGE, 4 * PAGE) == 0, ctypes.get_errno()
            os.fsync(f.fileno())
        sync_dir()
        stop()
        start('fault', fault_env)

        def verify(contents, allocated):
            st = target.stat()
            assert (st.st_size, st.st_blocks) == (len(contents), allocated // 512), (st.st_size, st.st_blocks)
            assert target.read_bytes() == contents

        with target.open('r+b', buffering=0) as f:
            arm.touch()
            try:
                assert fallocate(f.fileno(), PUNCH_HOLE | KEEP_SIZE, PAGE, 3 * PAGE) == -1
                assert ctypes.get_errno() == errno.EIO and hit.exists(), ctypes.get_errno()
            finally:
                arm.unlink()
            verify(data, 6 * PAGE)
            os.fdatasync(f.fileno())
        stop()
        start('reopen-after-eio')
        verify(data, 6 * PAGE)
        with target.open('r+b', buffering=0) as f:
            assert fallocate(f.fileno(), PUNCH_HOLE | KEEP_SIZE, PAGE, 3 * PAGE) == 0, ctypes.get_errno()
            os.fdatasync(f.fileno())
        stop()
        start('reopen-after-retry')
        verify(data[:PAGE] + bytes(PAGE), 3 * PAGE)
        stop()
        print('EIO preserved bytes, EOF and exact block charge; successful retry survived reopen', flush=True)

    def allocate_fault():
        accepted = TAIL_WITNESS + hashlib.shake_256(b'committed allocated file').digest(PAGE - len(TAIL_WITNESS))
        sibling_data = hashlib.shake_256(b'earlier accepted sibling').digest(PAGE)
        arm, hit, fault_env = tail_fault()
        target = mount / 'target'
        sibling = mount / 'sibling'
        start('initial')
        with target.open('xb', buffering=0) as f:
            assert f.write(accepted) == len(accepted)
            os.fsync(f.fileno())
        sync_dir()
        stop()
        start('fault', fault_env)

        def state(path):
            info = path.stat()
            return info.st_size, info.st_blocks

        prior = state(target)
        with target.open('r+b', buffering=0) as f, sibling.open('xb', buffering=0) as g:
            assert g.write(sibling_data) == len(sibling_data)
            arm.touch()
            try:
                assert fallocate(f.fileno(), 0, MIB, 4 * MIB) == -1
                assert ctypes.get_errno() == errno.EIO and hit.exists(), ctypes.get_errno()
            finally:
                arm.unlink()
            assert state(target) == prior and target.read_bytes() == accepted
            assert sibling.read_bytes() == sibling_data
            os.fsync(g.fileno())
            os.fsync(f.fileno())
        sync_dir()
        stop()
        start('reopen-after-eio')
        assert state(target) == prior, ('refused allocation changed reopened EOF or blocks', prior, state(target))
        assert target.read_bytes() == accepted and sibling.read_bytes() == sibling_data
        stop()
        print('EIO preserved allocation, EOF, exact bytes and sibling after export and reopen', flush=True)
        start('retry')
        with target.open('r+b', buffering=0) as f:
            assert fallocate(f.fileno(), 0, MIB, 4 * MIB) == 0, ctypes.get_errno()
            assert state(target) == (5 * MIB, prior[1] + 4 * MIB // 512)
            assert fallocate(f.fileno(), KEEP_SIZE, 6 * MIB, MIB) == 0, ctypes.get_errno()
            os.fsync(f.fileno())
        stop()
        start('reopen-after-retry')
        assert state(target) == (5 * MIB, prior[1] + 5 * MIB // 512)
        assert target.read_bytes() == accepted.ljust(5 * MIB, b'\x00')
        assert sibling.read_bytes() == sibling_data
        stop()
        print('funded allocation and KEEP_SIZE both survived reopen with exact block charge', flush=True)

    data = hashlib.shake_256(b'committed short tail').digest(3 * PAGE)
    pending = hashlib.shake_256(b'pending sibling bytes').digest(PAGE)
    expected = {}
    expected_blocks = {}
    try:
        ctl('pool', 'create', name, '--file-devices', '--no-mount', '--devices', member)
        if mode is not None:
            {'allocate-eio': allocate_fault, 'allocation-times': allocation_times,
             'punch': punch_reservations, 'punch-eio': punch_fault,
             'preallocated-half': preallocated_half_block,
             'shrink': shrink_reservations, 'truncate-into-hole': truncate_into_hole,
             'same-size': same_size_truncate,
             'same-size-times': truncate_times, 'resize-times': lambda: truncate_times(change_size=True),
             'chmod-times': ownership_or_mode_times,
             'chown-times': lambda: ownership_or_mode_times(chown=True),
             'equal-timestamp-updates': equal_timestamp_updates,
             'current-append-flag': current_append_flag,
             'negative-timestamps': negative_timestamps,
             'signed-timestamp-boundary': lambda: negative_timestamps(signed_boundary=True),
             'readonly-mounted-devices': readonly_mounted_devices,
             'mounted-character-device': mounted_character_device,
             'regular-file-readiness': regular_file_readiness,
             'advisory-lock-families': advisory_lock_families,
             'direct-truncate-eof': direct_truncate_eof,
             'current-direct-flag': current_direct_flag,
             'current-direct-read-flag': current_direct_read_flag,
             'hole-copy-eio': partial_hole_copy, 'partial-copy-atime': partial_copy_atime,
             'whole-copy-atime': whole_copy_atime,
             'partial-copy-append': partial_copy_append,
             'relatime-noatime-lifecycle': relatime_noatime_lifecycle,
             'relatime-noatime-read': relatime_noatime_read,
             'unlinked-hole-copy': unlinked_hole_copy,
             'unlinked-dest-hole-copy': lambda: unlinked_hole_copy(unlink_destination=True)}[mode]()
            return
        start('initial')
        cases = ('refused-cross', 'refused-gap', 'funded-cross', 'funded-gap')
        for prefix in ('', 'keep-'):
            for label in cases:
                with (mount / (prefix + label)).open('xb', buffering=0) as f:
                    assert f.write(data) == len(data)
                    os.fsync(f.fileno())
        sync_dir()
        for prefix, mode in (('', ZERO_RANGE), ('keep-', ZERO_RANGE | KEEP_SIZE)):
            for case, offset in (('refused-cross', PAGE), ('refused-gap', 4 * MIB)):
                label = prefix + case
                path = mount / label
                with (mount / 'sibling').open('w+b', buffering=0) as sibling, path.open('r+b', buffering=0) as f:
                    sibling.write(pending)
                    before = os.fstat(f.fileno())
                    ctypes.set_errno(0)
                    result = fallocate(f.fileno(), mode, offset, 128 * MIB)
                    assert result == -1 and ctypes.get_errno() == errno.ENOSPC, (label, result, ctypes.get_errno())
                    after = os.fstat(f.fileno())
                    print(f'{label}: ENOSPC, EOF {before.st_size} -> {after.st_size}', flush=True)
                    assert (after.st_size, after.st_blocks) == (before.st_size, before.st_blocks)
                    assert path.stat().st_size == len(data) and f.read() == data
                    sibling.seek(0)
                    assert sibling.read() == pending
                    os.fsync(sibling.fileno())
                    os.fsync(f.fileno())
                expected[label] = data
                expected_blocks[label] = before.st_blocks
            for case, offset, length in (('funded-cross', PAGE, 8 * PAGE),
                                         ('funded-gap', 4 * MIB, PAGE)):
                label = prefix + case
                path = mount / label
                with path.open('r+b', buffering=0) as f:
                    before = os.fstat(f.fileno())
                    assert fallocate(f.fileno(), mode, offset, length) == 0, (label, ctypes.get_errno())
                    after = os.fstat(f.fileno())
                    eof = len(data) if mode & KEEP_SIZE else offset + length
                    assert after.st_size == eof, (label, after.st_size, eof)
                    new_charge = offset + length - max(len(data), offset)
                    assert (after.st_blocks - before.st_blocks) * 512 == new_charge, (label, after.st_blocks)
                    assert fallocate(f.fileno(), mode, offset, length) == 0, (label, ctypes.get_errno())
                    assert os.fstat(f.fileno()).st_blocks == after.st_blocks
                    expected_blocks[label] = after.st_blocks
                    os.fsync(f.fileno())
                    expected[label] = data[:offset].ljust(eof, b'\x00')
                    assert f.read() == expected[label], label
        expected['sibling'] = pending
        expected_blocks['sibling'] = PAGE // 512
        sync_dir()
        stop()
        start('reopen')
        for label, payload in expected.items():
            path = mount / label
            actual = path.stat()
            assert actual.st_size == len(payload), (label, 'reopened EOF', actual.st_size, len(payload))
            assert actual.st_blocks == expected_blocks[label], (label, 'reopened block count', actual.st_blocks)
            assert path.read_bytes() == payload, label
        with (mount / 'funded-gap').open('rb') as gap:
            hole = os.lseek(gap.fileno(), 0, os.SEEK_HOLE)
            assert len(data) <= hole < MIB, hole
            assert os.lseek(gap.fileno(), MIB, os.SEEK_HOLE) == MIB
        stop()
        print('extending and KEEP_SIZE refusals, funded ranges, and sibling reopened exactly', flush=True)
    finally:
        if os.path.ismount(mount):
            sp.run(['umount', mount], timeout=10, check=True)
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Check FUSE range allocation and punch')
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--allocate-eio', dest='mode', action='store_const', const='allocate-eio',
                      help='check ordinary allocation with an injected member read error')
    mode.add_argument('--allocation-times', dest='mode', action='store_const', const='allocation-times',
                      help='check ordinary allocation and KEEP_SIZE timestamps after reopen')
    mode.add_argument('--preallocated-half', dest='mode', action='store_const', const='preallocated-half',
                      help='check writes into both halves of a preallocated block after reopen')
    mode.add_argument('--punch', dest='mode', action='store_const', const='punch',
                      help='check unwritten reservation release past EOF')
    mode.add_argument('--punch-eio', dest='mode', action='store_const', const='punch-eio',
                      help='check that a failed crossing punch preserves bytes and reservations')
    mode.add_argument('--shrink', dest='mode', action='store_const', const='shrink',
                      help='check unwritten reservation release on a mounted shrink')
    mode.add_argument('--truncate-into-hole', dest='mode', action='store_const', const='truncate-into-hole',
                      help='check the exact sparse image after clean remount')
    mode.add_argument('--same-size', dest='mode', action='store_const', const='same-size',
                      help='check reservation release on a same-size truncate or empty O_TRUNC')
    mode.add_argument('--same-size-times', dest='mode', action='store_const', const='same-size-times',
                      help='check timestamps from same-size truncate and empty O_TRUNC')
    mode.add_argument('--resize-times', dest='mode', action='store_const', const='resize-times',
                      help='check timestamps from truncate growth, shrink, and nonempty O_TRUNC')
    mode.add_argument('--chmod-times', dest='mode', action='store_const', const='chmod-times',
                      help='check ctime after setting the current mode explicitly')
    mode.add_argument('--chown-times', dest='mode', action='store_const', const='chown-times',
                      help='check ctime after setting the current UID or GID explicitly')
    mode.add_argument('--equal-timestamp-updates', dest='mode', action='store_const',
                      const='equal-timestamp-updates', help='check ctime after assigning existing atime or mtime')
    mode.add_argument('--current-append-flag', dest='mode', action='store_const',
                      const='current-append-flag', help='check F_SETFL O_APPEND on positioned writes')
    mode.add_argument('--current-direct-flag', dest='mode', action='store_const',
                      const='current-direct-flag', help='check F_SETFL O_DIRECT on positioned writes')
    mode.add_argument('--signed-timestamp-boundary', dest='mode', action='store_const',
                      const='signed-timestamp-boundary',
                      help='check the lowest signed POSIX nanoseconds after reopen')
    mode.add_argument('--negative-timestamps', dest='mode', action='store_const',
                      const='negative-timestamps',
                      help='check exact pre-epoch file and directory timestamps')
    mode.add_argument('--readonly-mounted-devices', dest='mode', action='store_const',
                      const='readonly-mounted-devices',
                      help='check device I/O through a read-only filesystem')
    mode.add_argument('--mounted-character-device', dest='mode', action='store_const',
                      const='mounted-character-device', help='check a working 1:3 character device')
    mode.add_argument('--regular-file-readiness', dest='mode', action='store_const',
                      const='regular-file-readiness', help='check regular-file poll and select')
    mode.add_argument('--advisory-lock-families', dest='mode', action='store_const',
                      const='advisory-lock-families', help='check independent flock and POSIX locks')
    mode.add_argument('--direct-truncate-eof', dest='mode', action='store_const',
                      const='direct-truncate-eof', help='check direct writes past a truncated EOF')
    mode.add_argument('--current-direct-read-flag', dest='mode', action='store_const',
                      const='current-direct-read-flag', help='check F_SETFL O_DIRECT on positioned reads')
    mode.add_argument('--hole-copy-eio', dest='mode', action='store_const', const='hole-copy-eio',
                      help='check that a failed hole copy leaves the destination EOF and allocation intact')
    mode.add_argument('--unlinked-hole-copy', dest='mode', action='store_const', const='unlinked-hole-copy',
                      help='check a partial hole copy after unlink and source pathname reuse')
    mode.add_argument('--unlinked-dest-hole-copy', dest='mode', action='store_const', const='unlinked-dest-hole-copy',
                      help='check a partial hole copy after unlink and destination pathname reuse')
    mode.add_argument('--partial-copy-atime', dest='mode', action='store_const', const='partial-copy-atime',
                      help='check source timestamps on partial copies and EOF')
    mode.add_argument('--whole-copy-atime', dest='mode', action='store_const', const='whole-copy-atime',
                      help='check source timestamps on whole-file clones and exact recovery')
    mode.add_argument('--partial-copy-append', dest='mode', action='store_const', const='partial-copy-append',
                      help='check F_SETFL O_APPEND on positioned copies to named and unlinked destinations')
    mode.add_argument('--relatime-noatime-lifecycle', dest='mode', action='store_const',
                      const='relatime-noatime-lifecycle', help='check unread O_NOATIME open and close')
    mode.add_argument('--relatime-noatime-read', dest='mode', action='store_const',
                      const='relatime-noatime-read', help='check current O_NOATIME flags on observed reads')
    args = parser.parse_args()
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode)
