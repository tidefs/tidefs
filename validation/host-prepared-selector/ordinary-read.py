#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise native FUSE READ without a WRITE service or pending fsync."""
import contextlib
import ctypes
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import select
import signal
import subprocess as sp
import sys
import tempfile
import time

bin_dir, scratch = map(Path, sys.argv[1:3])
mode = sys.argv[3]
assert mode in ('ordinary-read', 'ordinary-control', 'ordinary-timeout', 'ordinary-interrupt', 'ordinary-owner-loss', 'manifest-warm', 'manifest-control', 'manifest-replace-damage', 'manifest-grain-4k', 'manifest-grain-16k', 'manifest-grain-32k', 'manifest-pages', 'manifest-pages-control')
assert os.geteuid() == 0 and scratch.is_mount()
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
cli = bin_dir / 'tidefsctl'


def until(check, timeout=8):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if check():
            return
        time.sleep(.01)
    raise AssertionError('condition did not become ready')


def command(*args):
    return sp.check_output(args, text=True, timeout=25).strip()


def stop(process):
    if process.poll() is None:
        process.kill()
        process.wait(timeout=5)


with tempfile.TemporaryDirectory(prefix='qas', dir=scratch) as area, contextlib.ExitStack() as lifetime:
    root = Path(area)
    disk_image = root / 'member'
    with disk_image.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 512 << 20)
        os.fsync(f.fileno())
    disk = Path(command('losetup', '--find', '--show', disk_image))
    disk_id = disk.stat().st_rdev

    def detach():
        assert disk.stat().st_rdev == disk_id
        assert command('losetup', '-n', '-O', 'BACK-FILE', disk) == str(disk_image)
        command('losetup', '-d', disk)

    lifetime.callback(detach)
    mountpoint = root / 'mnt'
    mountpoint.mkdir()
    endpoint = root / 'service'
    endpoint.mkdir(mode=0o700)
    held, release, trace = (root / x for x in ('held', 'release', 'trace'))
    clean = hashlib.shake_256(b'committed').digest(256 << 10)
    manifest = mode.startswith('manifest-')
    retain = manifest and mode != 'manifest-control'
    page_cache = mode == 'manifest-pages'
    page_trial = page_cache or mode == 'manifest-pages-control'
    replace_and_damage = mode == 'manifest-replace-damage'
    grain = {'manifest-grain-4k': 4096, 'manifest-grain-16k': 16384, 'manifest-grain-32k': 32768}.get(mode)
    if grain:
        os.environ['TIDEFS_CONTENT_CHUNK_SIZE'] = str(grain)
    owner_loss = mode == 'ordinary-owner-loss'
    injected = mode in ('ordinary-timeout', 'ordinary-interrupt', 'ordinary-owner-loss')
    name = root.name
    mounted_owner = None
    reader = None

    def mounted():
        return any(row.split()[4] == str(mountpoint) for row in Path('/proc/self/mountinfo').read_text().splitlines())

    def retire():
        if mounted_owner is not None:
            stop(mounted_owner)
        if mounted():
            command('umount', '--lazy', '--no-canonicalize', mountpoint)

    lifetime.callback(retire)
    for attempt in range(10):
        create = sp.run([cli, 'pool', 'create', '--no-mount', name, '--devices', disk],
                        capture_output=True, text=True, timeout=25)
        if create.returncode == 0:
            break
        assert attempt < 9 and 'is locked by another holder' in create.stderr, create.stderr
        time.sleep(.15)

    env = dict(os.environ, LD_PRELOAD=str(bin_dir / 'hold.so'),
               TIDEFS_TEST_SELECTOR_MEMBER=str(disk), TIDEFS_TEST_HOST_READ_LOG=str(trace))
    if injected:
        env.update(TIDEFS_TEST_HOST_READ_HELD=str(held), TIDEFS_TEST_HOST_READ_RELEASE=str(release))
    worker = sp.Popen([bin_dir / 'tidefs-host-selector', '--read', endpoint, '1'], env=env)
    lifetime.callback(stop, worker)
    until(lambda: (endpoint / 'read').is_socket())
    assert not (endpoint / 'write').exists()

    def import_args(read_only):
        return [cli, 'pool', 'import', name, '--foreground', '--devices', disk,
                '--mountpoint', mountpoint, '-o', 'noatime', *(['--read-only'] if read_only else [])]

    def mount(read_only=False):
        env = os.environ.copy()
        if not read_only and mode != 'ordinary-control':
            env['TIDEFS_EXPERIMENT_HOST_READ'] = str(endpoint)
            if retain:
                env['TIDEFS_EXPERIMENT_HOST_READ_MANIFEST'] = '1'
            if page_cache:
                env['TIDEFS_EXPERIMENT_HOST_READ_PAGES'] = '1'
        with (root / ('cold.log' if read_only else 'live.log')).open('xb') as log:
            owner = sp.Popen(import_args(read_only), env=env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        until(lambda: owner.poll() is not None or mounted())
        assert owner.poll() is None
        return owner

    def probe_read(fd, interrupt=False, offset=8192):
        source, sink = os.pipe()
        pid = os.fork()
        if pid == 0:
            os.close(source)
            if interrupt:
                signal.signal(signal.SIGUSR1, lambda *_: None)
                signal.siginterrupt(signal.SIGUSR1, True)
            libc = ctypes.CDLL(None, use_errno=True)
            libc.posix_memalign.argtypes = [ctypes.POINTER(ctypes.c_void_p), ctypes.c_size_t, ctypes.c_size_t]
            libc.pread.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int64]
            libc.pread.restype = ctypes.c_ssize_t
            page = ctypes.c_void_p()
            if libc.posix_memalign(ctypes.byref(page), 4096, 4096) != 0:
                os._exit(201)
            n = libc.pread(fd, page, 4096, offset)
            result = ctypes.string_at(page, n) if n >= 0 else str(ctypes.get_errno()).encode()
            os.write(sink, result)
            os._exit(0)
        os.close(sink)
        return pid, source

    def receive(source):
        assert select.select([source], [], [], 4)[0], 'FUSE READ did not reply'
        return os.read(source, 8192)

    def page_now(fd, offset):
        import mmap
        with mmap.mmap(-1, 4096) as page:
            try:
                n = os.preadv(fd, (page,), offset)
            except OSError as error:
                assert error.errno == errno.EIO, error
                return None
            return page[:n]

    def rows():
        return trace.read_text().splitlines() if trace.exists() else []

    def choices():
        with disk.open('rb', buffering=0) as f:
            return tuple(os.pread(f.fileno(), 216, i) for i in (282624, 286720, 290816))

    def takeover_after_release(before):
        mounted_owner.kill()
        assert mounted_owner.wait(timeout=6) == -signal.SIGKILL
        command('umount', '--lazy', '--no-canonicalize', mountpoint)
        assert worker.poll() is None and (not release.exists()) and choices() == before
        attempt = sp.run(import_args(True), capture_output=True, text=True, timeout=6)
        assert attempt.returncode != 0 and 'still has delegated member I/O in flight' in attempt.stderr, attempt.stderr
        record, = (p for p in Path('/run/tidefs/import').iterdir() if len(p.name) == 32)
        with record.open('rb') as claim:
            def available():
                try:
                    fcntl.flock(claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return False
                fcntl.flock(claim, fcntl.LOCK_UN)
                return True
            assert not available()
            print('READ worker retains import claim after owner death; replacement import refused', flush=True)
            release.touch(exist_ok=False)
            until(available)
        assert worker.poll() is None and choices() == before

    try:
        mounted_owner = mount()
        with (mountpoint / 'committed').open('xb', buffering=0) as seed:
            assert seed.write(clean) == len(clean)
            os.fsync(seed.fileno())
        before = choices()
        reader = os.open(mountpoint / 'committed', os.O_RDONLY | os.O_DIRECT)
        child, source = probe_read(reader, interrupt=mode == 'ordinary-interrupt')
        try:
            if injected:
                until(held.is_file, timeout=2)
                assert len(rows()) == 3 and not select.select([source], [], [], 0)[0]
                if owner_loss:
                    takeover_after_release(before)
                    assert receive(source) in {str(e).encode() for e in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO)}
                else:
                    if mode == 'ordinary-interrupt':
                        os.kill(child, signal.SIGUSR1)
                    want = errno.EINTR if mode == 'ordinary-interrupt' else errno.EIO
                    assert receive(source) == str(want).encode()
                    assert worker.poll() is None and not release.exists() and len(rows()) == 3
                    assert choices() == before
                    # The caller is done. A conflicting request is still refused
                    # until the media operation, rather than its reply, ends.
                    try:
                        (mountpoint / 'must-not-appear').touch(exist_ok=False)
                    except OSError as error:
                        assert error.errno == errno.EBUSY, error
                    else:
                        raise AssertionError('mutation admitted over abandoned READ')
                    print(f'{mode}: original replied {errno.errorcode[want]}; worker remains held and mutation refused', flush=True)
                    release.touch(exist_ok=False)
                    until(lambda: len(rows()) == 4)
                    def write_after_drain():
                        try:
                            (mountpoint / 'after').write_bytes(b'after drain')
                            return True
                        except OSError as error:
                            assert error.errno == errno.EBUSY, error
                            return False
                    until(write_after_drain)
                    print('worker drained; following mutation admitted without reopening', flush=True)
            else:
                assert receive(source) == clean[8192:12288]
                if mode == 'ordinary-control':
                    assert not rows()
                    print('READ disabled: direct page exact, no worker member calls', flush=True)
                else:
                    calls = rows()
                    assert len(calls) == 4 and all(r.split()[1] == r.split()[2] for r in calls)
                    assert choices() == before
                    print('READ enabled without WRITE service: exact direct page from four host member preads', flush=True)
                    if manifest:
                        first_bytes = sum(int(row.split()[2]) for row in calls)
                        prior_calls = len(calls)
                        assert page_now(reader, 131072) == clean[131072:135168]
                        repeat = rows()[prior_calls:]
                        assert len(repeat) == (2 if retain else 4), repeat
                        assert all(r.split()[1] == r.split()[2] for r in repeat), repeat
                        repeat_bytes = sum(int(row.split()[2]) for row in repeat)
                        print(f'cold: 4 preads, {first_bytes} bytes; next chunk: {len(repeat)} preads, {repeat_bytes} bytes', flush=True)
                        assert int(calls[2].split()[1]) == (grain or 128 * 1024) + 268
                        if page_trial:
                            # The previous read warmed chunk 1, not chunk 0.
                            before_calls = len(rows())
                            assert page_now(reader, 131072 + 4096) == clean[135168:139264]
                            read = rows()[before_calls:]
                            assert len(read) == 2, read
                            assert [int(r.split()[1]) for r in read] == ([96, 4096] if page_cache else [131340, 493]), read
                            data_frame = int(repeat[0].split()[0])
                            print(f'within the same body: 2 preads, {sum(int(r.split()[1]) for r in read)} bytes', flush=True)
                            def assert_failed(offset):
                                assert page_now(reader, offset) is None
                            with disk.open('r+b', buffering=0) as raw:
                                def damaged(offset, body):
                                    original = os.pread(raw.fileno(), 1, offset)
                                    assert len(original) == 1
                                    try:
                                        assert os.pwrite(raw.fileno(), bytes([original[0] ^ 128]), offset) == 1
                                        os.fsync(raw.fileno())
                                        body()
                                    finally:
                                        assert os.pwrite(raw.fileno(), original, offset) == 1
                                        os.fsync(raw.fileno())

                                def island():
                                    good = clean[135168:139264] if page_cache else None
                                    assert page_now(reader, 135168) == good
                                    assert page_now(reader, 131072 + 32768) is None

                                damaged(data_frame + 96 + 44 + 32768 + 19, island)
                                damaged(data_frame, lambda: assert_failed(135168))
                            assert page_now(reader, 135168) == clean[135168:139264]
                            print(f'sibling isolation={page_cache}; requested damage and raw header damage refused', flush=True)
                            successor = hashlib.shake_256(b'new mounted generation').digest(len(clean))
                            os.close(reader)
                            reader = None
                            with (mountpoint / 'committed').open('r+b', buffering=0) as writer:
                                assert writer.write(successor) == len(successor)
                                os.fsync(writer.fileno())
                            reader = os.open(mountpoint / 'committed', os.O_RDONLY | os.O_DIRECT)
                            before_calls = len(rows())
                            assert page_now(reader, 135168) == successor[135168:139264]
                            assert [int(r.split()[1]) for r in rows()[before_calls:]][-2:] == [131340, 493], rows()[before_calls:]
                            clean = successor
                            print('in-place successor forces whole-body verification before a new warm hit', flush=True)
                        if grain:
                            # Disjoint, independently framed objects in the
                            # existing format are the cost/control, not a
                            # proposed change to the allocation grain.
                            data_frame = int(calls[2].split()[0])
                            with disk.open('r+b', buffering=0) as raw:
                                offset = data_frame + grain // 2
                                original = os.pread(raw.fileno(), 1, offset)
                                assert len(original) == 1
                                try:
                                    assert os.pwrite(raw.fileno(), bytes([original[0] ^ 128]), offset) == 1
                                    os.fsync(raw.fileno())
                                    assert page_now(reader, 131072) == clean[131072:135168]
                                    assert page_now(reader, 8192) is None
                                    print('damaged object rejected; disjoint object verified while the damage remained', flush=True)
                                finally:
                                    assert os.pwrite(raw.fileno(), original, offset) == 1
                                    os.fsync(raw.fileno())
                            assert page_now(reader, 8192) == clean[8192:12288]
                        if replace_and_damage:
                            successor = hashlib.shake_256(b'replacement').digest(len(clean))
                            with (mountpoint / 'replacement').open('xb', buffering=0) as writer:
                                assert writer.write(successor) == len(successor)
                                os.fsync(writer.fileno())
                            os.replace(mountpoint / 'replacement', mountpoint / 'committed')
                            os.close(reader)
                            reader = os.open(mountpoint / 'committed', os.O_RDONLY | os.O_DIRECT)
                            prior_calls = len(rows())
                            assert page_now(reader, 8192) == successor[8192:12288]
                            calls = rows()[prior_calls:]
                            assert len(calls) == 4, calls
                            clean = successor
                            print('new open after replacing the name verifies the successor manifest and bytes', flush=True)
                            # Alter one byte in the selected plain payload, outside the
                            # requested page. Restore it before the clean cold reopen.
                            data_frame = int(calls[2].split()[0])
                            with disk.open('r+b', buffering=0) as raw:
                                offset = data_frame + (32 << 10)
                                original = os.pread(raw.fileno(), 1, offset)
                                assert len(original) == 1
                                try:
                                    assert os.pwrite(raw.fileno(), bytes([original[0] ^ 128]), offset) == 1
                                    os.fsync(raw.fileno())
                                    prior_calls = len(rows())
                                    assert page_now(reader, 8192) is None
                                    assert len(rows()[prior_calls:]) == 2, rows()[prior_calls:]
                                    print('retained manifest did not serve unverified payload: out-of-page damage returned EIO', flush=True)
                                finally:
                                    assert os.pwrite(raw.fileno(), original, offset) == 1
                                    os.fsync(raw.fileno())
                            assert page_now(reader, 8192) == clean[8192:12288]
        finally:
            release.touch(exist_ok=True)
            os.close(source)
            with contextlib.suppress(ProcessLookupError):
                os.kill(child, signal.SIGKILL)
            os.waitpid(child, 0)
        if owner_loss:
            with contextlib.suppress(OSError):
                os.close(reader)
        else:
            os.close(reader)
            command(cli, 'pool', 'export', name)
            assert mounted_owner.wait(timeout=12) == 0 and not mounted()
        reader = None
        mounted_owner = mount(read_only=True)
        assert sorted(f.name for f in mountpoint.iterdir()) == (['after', 'committed'] if injected and not owner_loss else ['committed'])
        assert (mountpoint / 'committed').read_bytes() == clean
        if injected and not owner_loss:
            assert (mountpoint / 'after').read_bytes() == b'after drain'
        command(cli, 'pool', 'export', name)
        assert mounted_owner.wait(timeout=12) == 0
        print('exact cold namespace and file bytes', flush=True)
        for row in rows():
            print('READ', row, flush=True)
    except BaseException:
        for log in root.glob('*.log'):
            print(f'{log.name}:\n{log.read_text()}', file=sys.stderr)
        raise
    finally:
        if reader is not None:
            retire()
            with contextlib.suppress(OSError):
                os.close(reader)
