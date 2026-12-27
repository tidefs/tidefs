# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One independent FUSE handle. Keep close separate from a successful pwrite."""
import ctypes
import errno
import fcntl
import hashlib
import json
import mmap
import os
from pathlib import Path
import signal
import struct
import sys
import time


NAMES = ('older', 'younger', 'cold', 'control')
BLOCK = 4096
PATCH_AT = 137
PATCH = b'capacity native partial page update'
MARKER = b's8-raw-member-fail-this-one-append-only'
PRIMITIVE_FILE = 'primitive-burst'
PRIMITIVE_BYTES = 8 << 20
OLD_ATIME_NS = 978307200_000000000  # 2001-01-01 UTC
OLD_MTIME_NS = OLD_ATIME_NS + 1_000000000


def contents(pool, name, revision):
    if revision == 'patched':
        base = contents(pool, name, 'base')
        return base[:PATCH_AT] + PATCH + base[PATCH_AT + len(PATCH):]
    prefix = MARKER if (pool, name, revision) == ('a', 'older', 'new') else b''
    label = f'capacity-v1/{pool}/{name}/{revision}'.encode('ascii')
    return prefix + hashlib.shake_256(label).digest(BLOCK - len(prefix))


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def emit(event, **details):
    print(json.dumps(dict(event=event, at=time.monotonic_ns(), **details)), flush=True)


def force_stat(fd):
    # Linux statx UAPI: aligned 256-byte record, three fixed timestamp fields.
    # AT_EMPTY_PATH binds the original handle; AT_STATX_FORCE_SYNC requests
    # the FUSE owner's attributes rather than a kernel-only atime.
    libc = ctypes.CDLL(None, use_errno=True)
    out = (ctypes.c_uint64 * 32)()
    if libc.statx(fd, b'', 0x1000 | 0x2000, 0x7ff, ctypes.byref(out)) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    data = bytes(out)
    require(struct.unpack_from('=I', data)[0] & 0xe0 == 0xe0, 'statx omitted timestamps')
    def ns(offset):
        seconds, fraction = struct.unpack_from('=qI', data, offset)
        require(fraction < 1_000000000, 'invalid statx timestamp')
        return seconds * 1_000000000 + fraction
    return dict(atime=ns(64), ctime=ns(96), mtime=ns(112))


def interrupt_read(_signum, _frame):
    raise InterruptedError(errno.EINTR, 'test interrupted the parked read')


def verify(root, pool, changes):
    has_primitive = '--with-primitive' in changes
    require(set(os.listdir(root)) == set(NAMES) | ({PRIMITIVE_FILE} if has_primitive else set()),
            'wrong directory membership')
    for _ in range(2):
        for name in NAMES:
            actual = (root / name).read_bytes()
            digest = hashlib.sha256(actual).hexdigest()
            expected = contents(pool, name, 'patched' if f'{name}:patched' in changes else
                                'new' if name in changes else 'base')
            emit('recovered', file=name, length=len(actual), sha256=digest,
                 expected_sha256=hashlib.sha256(expected).hexdigest())
            require(expected == actual, f'{pool}/{name}: wrong cold image')

        if has_primitive:
            check_primitive(root, pool, write=False)


def check_primitive(root, pool, *, write):
    with (root / PRIMITIVE_FILE).open('xb' if write else 'rb', buffering=0) as file:
        for offset in range(0, PRIMITIVE_BYTES, 128 << 10):
            expected = hashlib.shake_256(f'primitive/{pool}/{offset}'.encode()).digest(128 << 10)
            if write:
                require(file.write(expected) == len(expected), 'short primitive seed')
            else:
                require(file.read(len(expected)) == expected, 'wrong recovered primitive bytes')
        if write:
            os.fsync(file.fileno())
        else:
            require(not file.read(1), 'extra primitive fixture bytes')


def slots(paths):
    # Open independent descriptions to exercise cross-process contention.
    files = []
    try:
        for name in paths:
            fd = os.open(name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
            files.append(fd)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                emit('occupied', path=name)
                return
        emit('locked', paths=paths)
        require(sys.stdin.buffer.read(1) == b'R', 'slot holder lost its controller')
    finally:
        for fd in files:
            os.close(fd)


def main():
    if sys.argv[1] == 'slots':
        slots(sys.argv[2:])
        return
    operation, mount, pool, *args = sys.argv[1:]
    root = Path(mount)
    require(root.is_mount(), 'ordinary directory is not a mounted test')
    if operation == 'seed':
        for name in NAMES:
            with (root / name).open('xb', buffering=0) as f:
                require(f.write(contents(pool, name, 'base')) == BLOCK, 'short seed')
                os.fsync(f.fileno())
        directory = os.open(root, os.O_DIRECTORY | os.O_RDONLY)
        os.fsync(directory)
        os.close(directory)
        emit('seeded')
        return
    if operation == 'recover':
        verify(root, pool, args)
        emit('verified')
        return
    if operation == 'seed-primitive':
        check_primitive(root, pool, write=True)
        return
    if operation == 'seed-atime':
        for name in NAMES:
            fd = os.open(root / name, os.O_RDONLY)
            try:
                os.utime(fd, ns=(OLD_ATIME_NS, OLD_MTIME_NS))
                os.fsync(fd)
            finally:
                os.close(fd)
        emit('atime-seeded')
        return
    # Descriptors are opened before the gate. The observer never shares a
    # file description with the writer and the cold handle has not read yet.
    name, access = args
    writable = access in ('writer', 'dup-writer', 'write-only', 'mapped-sync')
    flags = {'write-only': os.O_WRONLY, 'mapped-sync': os.O_RDWR | os.O_SYNC}.get(
        access, os.O_RDWR if writable else os.O_RDONLY)
    if access == 'noatime-reader':
        flags |= os.O_NOATIME
    if access == 'interruptible':
        flags |= os.O_DIRECT
    fd = os.open(root / name, flags)
    duplicate = os.dup(fd) if access in ('dup-writer', 'dup-reader') else None
    directory = os.open(root, os.O_DIRECTORY | os.O_RDONLY) if access == 'dup-reader' else None
    emit('open', name=name, access=access, ino=os.fstat(fd).st_ino)
    for line in sys.stdin:
        cmd = line.strip()
        details = {}
        if cmd == 'interrupt-read':
            signal.signal(signal.SIGUSR1, interrupt_read)
        emit('issuing', command=cmd)
        try:
            if cmd in ('write', 'revert'):
                require(writable, 'write requires independent writer')
                image = contents(pool, name, 'base' if cmd == 'revert' else 'new')
                require(os.pwrite(fd, image, 0) == BLOCK, 'short overwrite')
            elif cmd == 'deny-read':
                try:
                    os.pread(fd, 1, 0)
                except OSError as exc:
                    require(exc.errno == errno.EBADF, 'not a write-only read rejection')
                else:
                    raise RuntimeError('userspace read succeeded on the write-only descriptor')
            elif cmd == 'patch':
                require(os.pwrite(fd, PATCH, PATCH_AT) == len(PATCH), 'short partial write')
            elif cmd == 'stat-times':
                details = force_stat(fd)
            elif cmd == 'age':
                os.utime(fd, ns=(OLD_ATIME_NS, OLD_MTIME_NS))
                os.fsync(fd)
            elif cmd == 'eof':
                with mmap.mmap(-1, BLOCK) as aligned:
                    require(os.preadv(fd, [aligned], BLOCK) == 0, 'expected EOF on the one-page fixture')
            elif cmd == 'interrupt-read':
                try:
                    with mmap.mmap(-1, BLOCK) as aligned:
                        os.preadv(fd, [aligned], 0)
                except InterruptedError:
                    details['interrupted'] = True
                else:
                    raise RuntimeError('parked read unexpectedly succeeded')
                finally:
                    signal.signal(signal.SIGUSR1, signal.SIG_DFL)
            elif cmd == 'mapped-sync':
                require(access == 'mapped-sync', 'needs original O_SYNC writer mapping')
                with mmap.mmap(fd, BLOCK, access=mmap.ACCESS_WRITE) as page:
                    require(page[:] == contents(pool, name, 'base'), 'wrong mapped input bytes')
                    page[:] = contents(pool, name, 'new')
                    page.flush()
            elif cmd in ('base', 'new', 'refault-base', 'refault-new'):
                # Drop the kernel page without asking the filesystem to
                # bypass its own buffer cache. The controller checks that
                # the next syscall actually reaches the selected host lane.
                if cmd.startswith('refault-'):
                    os.posix_fadvise(fd, 0, BLOCK, os.POSIX_FADV_DONTNEED)
                data = os.pread(fd, BLOCK, 0)
                require(data == contents(pool, name, cmd.removeprefix('refault-')),
                        'wrong observed bytes')
            elif cmd == 'sync':
                os.fsync(fd)
            elif cmd == 'sync-dir':
                require(directory is not None, 'sync-dir needs the original directory handle')
                os.fsync(directory)
            elif cmd == 'sync-mount':
                require(directory is not None, 'sync-mount needs the original directory handle')
                libc = ctypes.CDLL(None, use_errno=True)
                if libc.syncfs(directory) != 0:
                    error = ctypes.get_errno()
                    raise OSError(error, os.strerror(error))
            elif cmd == 'close-dir':
                require(directory is not None, 'no directory handle to release')
                os.close(directory)
                directory = None
            elif cmd == 'seal':
                # Closing a duplicate triggers FLUSH on the Linux mounted
                # carrier but leaves the original open for the later FSYNC.
                require(duplicate is not None, 'seal requires a live duplicate')
                os.close(duplicate)
                duplicate = None
            elif cmd == 'close':
                require(duplicate is None, 'close the duplicate with seal first')
                require(directory is None, 'close the directory before releasing the file')
                os.close(fd)
            else:
                raise ValueError(cmd)
        except OSError as exc:
            emit('error', command=cmd, errno=exc.errno, detail=str(exc))
            return
        emit('ok', command=cmd, **details)
        if cmd == 'close':
            return


if __name__ == '__main__':
    main()
