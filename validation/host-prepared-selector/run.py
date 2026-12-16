#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check real singleton selector custody and the bounded native receiver."""
import contextlib
import ctypes
import collections
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import signal
import select
import subprocess as sp
import sys
import tempfile
import time

bin_dir, scratch = map(Path, sys.argv[1:3])
mode = sys.argv[3]
range_cases = {'park-range-release': 'release', 'park-range-early-loss': 'early-loss',
               'park-range-loss': 'loss', 'park-range-owner-loss': 'owner-loss',
               'park-quote-small': 'release', 'park-quote-large': 'release',
               'park-quote-unaligned': 'release', 'park-quote-witness': 'early-loss',
               'park-quote-below': 'release', 'park-quote-above': 'release',
               'park-claim-short': 'release', 'park-claim-equal': 'release',
               'park-claim-flat': 'release', 'park-claim-witness': 'early-loss',
               'park-claim-reuse': 'release', 'park-claim-late': 'loss',
               'park-small-map-read-control': 'release', 'park-small-map-read-once': 'release',
               'park-small-map-read-bad': 'release',
               'park-small-map-prefix-append': 'release', 'park-small-map-prefix-barrier': 'release',
               'park-small-map-prefix-barrier-cut': 'release',
               'park-small-map-host-prepare': 'release',
               'park-small-map-host-pair': 'release',
               'park-small-map-host-pair-cut': 'release',
               'park-small-map-host-prepare-barrier': 'release',
               'park-small-map-host-prepare-bad-readback': 'release',
               'park-small-map-host-prepare-owner-loss': 'release',
               'park-small-map-host-prepare-worker-loss': 'release',
               'park-small-map-release': 'release', 'park-small-map-witness': 'early-loss',
               'park-small-map-late': 'loss', 'park-small-map-owner-loss': 'owner-loss'}
small_map_case = mode.startswith('park-small-map-')
owner_read_case = mode.startswith('park-small-map-read-')
hosted_pair = mode.startswith('park-small-map-host-pair')
hosted_prepare = mode.startswith('park-small-map-host-prepare') or hosted_pair
hosted_barrier = mode == 'park-small-map-host-prepare-barrier'
hosted_bad = mode == 'park-small-map-host-prepare-bad-readback'
hosted_owner_loss = mode in ('park-small-map-host-prepare-owner-loss', 'park-small-map-host-pair-cut')
hosted_worker_loss = mode == 'park-small-map-host-prepare-worker-loss'
prefix_cut = mode == 'park-small-map-prefix-barrier-cut' or hosted_owner_loss or hosted_worker_loss or hosted_bad
prefix_stage = ('barrier' if hosted_barrier else 'append') if hosted_prepare else (mode.removeprefix('park-small-map-prefix-').removesuffix('-cut')
                                               if mode.startswith('park-small-map-prefix-') else None)
read_bad = mode == 'park-small-map-read-bad'
claim_case = mode.startswith('park-claim-')
claim_reuse = mode == 'park-claim-reuse'
claim_short = mode == 'park-claim-short' or claim_reuse
claim_flat = mode == 'park-claim-flat'
# Seed layout fixes both 2-row ordinary claims at 133,987 units. The
# bounded test adds a ceiling to the real owner ledger after its actual
# capacity check, without changing member capacity or bypassing admission.
claim_ceiling = 133987 + 142393 - (claim_short or claim_flat)
quote = mode.startswith('park-quote-')
range_edit = mode in range_cases
assert os.geteuid() == 0 and (range_edit or mode in ('release', 'loss', 'early-loss', 'owner-loss', 'park-release', 'park-loss',
                'park-early-loss', 'park-owner-loss', 'park-timeout', 'park-interrupt', 'join-control', 'park-data', 'park-read', 'read-join', 'park-read-corrupt', 'park-read-loss', 'park-read-pages', 'park-read-buffered', 'park-read-buffered-control'))
buffered = mode in ('park-read-buffered', 'park-read-buffered-control')
case = range_cases.get(mode) or {'join-control': 'release', 'park-data': 'release', 'park-read': 'release', 'read-join': 'release', 'park-read-corrupt': 'release', 'park-read-loss': 'release', 'park-read-pages': 'release', 'park-read-buffered': 'release', 'park-read-buffered-control': 'release'}.get(mode, mode.removeprefix('park-'))
park = mode.startswith('park-')
check_read = mode.startswith('park-read') or mode == 'read-join' or range_edit
assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert scratch.is_mount()
cli = bin_dir / 'tidefsctl'


def until(fn, timeout=6):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if fn():
            return
        time.sleep(.015)
    raise AssertionError('condition did not become ready')


def command(*args):
    return sp.check_output(args, text=True, timeout=25).strip()


with tempfile.TemporaryDirectory(prefix='qas', dir=scratch) as root:
    root = Path(root)
    image = root / 'member'
    with image.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 512 << 20)
        os.fsync(f.fileno())
    disk = Path(command('losetup', '--find', '--show', image))
    disk_id = disk.stat().st_rdev
    mnt = root / 'mnt'
    mnt.mkdir()
    name = root.name
    worker = read_worker = owner = None
    arm, reached, release = (root / x for x in ('arm', 'reached', 'release'))
    endpoint = root / 'service'
    endpoint.mkdir(mode=0o700)
    read_trace = root / 'read-preads'
    owner_log = root / 'live.log'
    fds = []
    sync_pid = probe = None
    peer_owner = peer_disk = peer_fd = peer_pid = None
    if prefix_stage:
        prefix_arm, prefix_held, prefix_release = (root / f'prefix-{part}' for part in ('arm', 'held', 'release'))
        peer_mount = root / 'peer-mnt'
        peer_mount.mkdir()
        peer_name = f'{name}_peer'
        peer_log = root / 'peer-preads'
        peer_bytes = hashlib.shake_256(b'other Pool committed page').digest(256 << 10)


    def mounted(path=mnt):
        # Unlike stat(2), mountinfo reports a disconnected FUSE mount.
        return any(row.split()[4] == str(path) for row in Path('/proc/self/mountinfo').read_text().splitlines())

    def wait_worker_detaches_claim():
        claim, = [p for p in Path('/run/tidefs/import').iterdir() if len(p.name) == 32]
        with claim.open('rb') as exact_claim:
            def available():
                try:
                    fcntl.flock(exact_claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                except BlockingIOError:
                    return False
                fcntl.flock(exact_claim, fcntl.LOCK_UN)
                return True
            until(available)

    def import_args(read_only):
        return [cli, 'pool', 'import', name, '--foreground', '--devices', disk,
                '--mountpoint', mnt, '-o', 'noatime', *(['--read-only'] if read_only else [])]

    def mount(read_only=False, recovery=False):
        env = os.environ.copy()
        if not read_only and not recovery:
            if small_map_case:
                env['TIDEFS_EXPERIMENT_SMALL_MAP'] = '1'
                env['TIDEFS_EXPERIMENT_MAPPING_FUSED'] = '1'
                env['TIDEFS_EXPERIMENT_MAPPING_RECEIPT_WINDOW'] = '1'
                env['TIDEFS_EXPERIMENT_TRACE_MAPPING_RENEWAL'] = '1'
                if owner_read_case:
                    env.update(LD_PRELOAD=str(bin_dir / 'hold.so'),
                               TIDEFS_EXPERIMENT_MAPPING_PHASES='1',
                               TIDEFS_TEST_OWNER_READ_ARM=str(arm),
                               TIDEFS_TEST_OWNER_READ_REACHED=str(reached),
                               TIDEFS_TEST_OWNER_READ_LOG=str(root / 'owner-preads'),
                               TIDEFS_TEST_SELECTOR_MEMBER=str(disk))
                    if mode != 'park-small-map-read-control':
                        env['TIDEFS_EXPERIMENT_MAPPING_ONE_READ'] = '1'
                    if read_bad:
                        env['TIDEFS_TEST_OWNER_READ_BAD'] = '1'
                        env['TIDEFS_EXPERIMENT_MAPPING_BORROWED_FRAMES'] = '1'
            if prefix_stage:
                env['TIDEFS_EXPERIMENT_MAPPING_ONE_READ'] = '1'
                if hosted_prepare:
                    env['TIDEFS_EXPERIMENT_HOST_MAPPING_PREPARE'] = '1'
                    if hosted_pair:
                        env['TIDEFS_EXPERIMENT_HOST_MAPPING_PAIR'] = '1'
                    if hosted_bad:
                        env.update(LD_PRELOAD=str(bin_dir / 'hold.so'),
                                   TIDEFS_TEST_CORRUPT_PREFIX_READBACK=str(prefix_release),
                                   TIDEFS_TEST_PREFIX_READBACK_FAULT_LOG=str(root / 'bad-prefix-readback'),
                                   TIDEFS_TEST_SELECTOR_MEMBER=str(disk))
                elif prefix_stage == 'append':
                    env.update(LD_PRELOAD=str(bin_dir / 'hold.so'),
                               TIDEFS_TEST_OWNER_PREFIX_ARM=str(prefix_arm),
                               TIDEFS_TEST_OWNER_PREFIX_HELD=str(prefix_held),
                               TIDEFS_TEST_OWNER_PREFIX_RELEASE=str(prefix_release),
                               TIDEFS_TEST_SELECTOR_MEMBER=str(disk))
                else:
                    env['TIDEFS_EXPERIMENT_HOLD_MAPPING_BARRIER'] = str(root)
            if claim_case:
                env['TIDEFS_EXPERIMENT_MAPPING_ADMISSION'] = f'{"flat" if claim_flat else "fixed"}:{claim_ceiling}'
            if quote:
                env['TIDEFS_EXPERIMENT_MAPPING_QUOTE'] = '1'
            env['TIDEFS_EXPERIMENT_HOST_SELECTOR'] = str(endpoint)
            if park:
                env['TIDEFS_EXPERIMENT_PARK_SELECTOR'] = '1'
            if check_read:
                env['TIDEFS_EXPERIMENT_HOST_READ'] = str(endpoint)
                if mode == 'park-read-pages' or buffered or range_edit:
                    env['TIDEFS_EXPERIMENT_HOST_READ_PAGES'] = '1'
                if mode == 'park-read-buffered':
                    env['TIDEFS_EXPERIMENT_HOST_BUFFERED_READ'] = '1'
        with (root / 'recover.log' if recovery else root / 'cold.log' if read_only else owner_log).open('xb') as log:
            owner = sp.Popen(import_args(read_only),
                             env=env, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        try:
            until(lambda: owner.poll() is not None or mounted(), timeout=12)
            assert owner.poll() is None
            return owner
        except BaseException:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=5)
            raise

    def choices():
        with disk.open('rb', buffering=0) as f:
            return [os.pread(f.fileno(), 216, offset) for offset in (282624, 286720, 290816)]

    def read_page(fd, offset=8192):
        import mmap
        libc = ctypes.CDLL(None, use_errno=True)
        libc.pread.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int64]
        libc.pread.restype = ctypes.c_ssize_t
        with mmap.mmap(-1, 4096) as page:
            aligned = ctypes.c_char.from_buffer(page)
            count = libc.pread(fd, ctypes.addressof(aligned), 4096, offset)
            del aligned
            if count < 0:
                raise OSError(ctypes.get_errno(), 'direct probe')
            return page[:count]

    def start_page_probe(fd):
        source, sink = os.pipe()
        pid = os.fork()
        if pid == 0:
            os.close(source)
            try:
                result = read_page(fd)
            except OSError as error:
                result = str(error.errno).encode()
            with contextlib.suppress(BrokenPipeError):
                os.write(sink, result)
            os._exit(0)
        os.close(sink)
        return pid, source

    def child_sync(fd):
        if case == 'interrupt':
            signal.signal(signal.SIGUSR1, lambda *_: None)
            signal.siginterrupt(signal.SIGUSR1, True)
            sync = ctypes.CDLL(None, use_errno=True).fsync
            sync.argtypes = [ctypes.c_int]
            sync.restype = ctypes.c_int
            result = sync(fd)  # Do not let Python retry EINTR.
            if result != -1 or ctypes.get_errno() != errno.EINTR:
                os._exit(10)
            result = sync(fd)
            os._exit(0 if result == -1 and ctypes.get_errno() == errno.EIO else 11)
        try:
            (os.fdatasync if mode == 'park-data' else os.fsync)(fd)
        except OSError as error:
            if hosted_worker_loss or hosted_bad:
                if error.errno != errno.EIO:
                    os._exit(15)
                try:
                    os.fsync(fd)
                except OSError as retry:
                    os._exit(14 if retry.errno == errno.EIO else 16)
                os._exit(17)
            if read_bad:
                os._exit(12 if error.errno == errno.EIO else 13)
            if case == 'owner-loss':
                os._exit(0 if error.errno in (errno.ENOTCONN, errno.ECONNABORTED, errno.EIO) else 5)
            if case == 'release' or error.errno != errno.EIO:
                os._exit(1)
            try:
                os.fsync(fd)
            except OSError as retry:
                os._exit(0 if retry.errno == errno.EIO else 2)
            os._exit(3)
        os._exit(0 if case == 'release' else 4)

    try:
        for attempt in range(10):
            create = sp.run([cli, 'pool', 'create', '--no-mount', name, '--devices', disk],
                            capture_output=True, text=True, timeout=25)
            if create.returncode == 0:
                break
            assert attempt < 9 and 'is locked by another holder' in create.stderr, create.stderr
            time.sleep(.15)
        env = dict(os.environ, LD_PRELOAD=str(bin_dir / 'hold.so'),
                   TIDEFS_TEST_SELECTOR_ARM=str(arm), TIDEFS_TEST_SELECTOR_REACHED=str(reached),
                   TIDEFS_TEST_SELECTOR_RELEASE=str(release), TIDEFS_TEST_SELECTOR_MEMBER=str(disk))
        if prefix_stage:
            image = root / 'peer-member'
            with image.open('xb') as f:
                os.posix_fallocate(f.fileno(), 0, 512 << 20)
                os.fsync(f.fileno())
            peer_disk = Path(command('losetup', '--find', '--show', image))
            peer_dev = peer_disk.stat().st_rdev
            for attempt in range(10):
                create = sp.run([cli, 'pool', 'create', '--no-mount', peer_name, '--devices', peer_disk],
                                capture_output=True, text=True, timeout=25)
                if create.returncode == 0:
                    break
                assert attempt < 9 and 'is locked by another holder' in create.stderr, create.stderr
                time.sleep(.15)
            env.update(TIDEFS_TEST_HOST_READ_PEER=str(peer_disk), TIDEFS_TEST_HOST_READ_PEER_LOG=str(peer_log))
        if hosted_barrier:
            env['TIDEFS_EXPERIMENT_HOLD_MAPPING_BARRIER'] = str(root)
        elif hosted_prepare:
            env.update(TIDEFS_TEST_OWNER_PREFIX_ARM=str(prefix_arm),
                       TIDEFS_TEST_OWNER_PREFIX_HELD=str(prefix_held),
                       TIDEFS_TEST_OWNER_PREFIX_RELEASE=str(prefix_release))
        if case == 'timeout':
            env['TIDEFS_TEST_SELECTOR_LONG_HOLD'] = '1'
        if case == 'early-loss':
            env['TIDEFS_TEST_SELECTOR_EARLY'] = '1'
        worker = sp.Popen([bin_dir / 'tidefs-host-selector', endpoint, '1'], env=env)
        until(lambda: (endpoint / 'write').is_socket())
        if check_read:
            if mode in ('park-read-corrupt', 'park-read-loss'):
                env['TIDEFS_TEST_HOST_READ_FAULT'] = mode.removeprefix('park-read-')
            read_worker = sp.Popen([bin_dir / 'tidefs-host-selector', '--read', endpoint, '1'],
                env=dict(env, TIDEFS_TEST_HOST_READ_LOG=str(read_trace)))
            until(lambda: (endpoint / 'read').is_socket())
        if prefix_stage:
            with (root / 'peer.log').open('xb') as log:
                peer_owner = sp.Popen([cli, 'pool', 'import', peer_name, '--foreground', '--devices', peer_disk,
                                      '--mountpoint', peer_mount, '-o', 'noatime'],
                                     env=dict(os.environ, TIDEFS_EXPERIMENT_HOST_READ=str(endpoint),
                                              TIDEFS_EXPERIMENT_HOST_SELECTOR=str(endpoint),
                                              TIDEFS_EXPERIMENT_PARK_SELECTOR='1',
                                              TIDEFS_EXPERIMENT_HOST_READ_PAGES='1'),
                                     stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
            until(lambda: peer_owner.poll() is not None or mounted(peer_mount), timeout=12)
            assert peer_owner.poll() is None, (root / 'peer.log').read_text()
            with (peer_mount / 'committed').open('xb', buffering=0) as seed:
                assert seed.write(peer_bytes) == len(peer_bytes)
                os.fsync(seed.fileno())
            peer_fd = os.open(peer_mount / 'committed', os.O_RDONLY | os.O_DIRECT)
        owner = mount()
        names = ['edited'] if range_edit else [f'f{i:02d}' for i in range(4)]
        if hosted_pair:
            names.append('second')
        if claim_case:
            names.append('accepted')
        payloads = {n: hashlib.shake_256(n.encode()).digest(16384) for n in names}
        range_chunks = {'park-quote-below': 212, 'park-quote-above': 213, 'park-quote-large': 256}.get(mode, 2)
        before_edit = hashlib.shake_256(b'committed range predecessor').digest(range_chunks * (128 << 10))
        edit_at = (128 << 10) + 4096 + (mode == 'park-quote-unaligned')
        replacement = hashlib.shake_256(b'aligned range replacement').digest(4096)
        for n in names:
            with (mnt / n).open('xb', buffering=0) as f:
                if range_edit:
                    assert f.write(before_edit) == len(before_edit)
                    os.fsync(f.fileno())
        if check_read:
            read_bytes = hashlib.shake_256(b'disjoint committed page').digest(256 << 10)
            with (mnt / 'committed').open('xb', buffering=0) as seed:
                assert seed.write(read_bytes) == len(read_bytes)
                os.fsync(seed.fileno())
        if buffered:
            # A hole and a short final page still take the normal path.
            sparse = bytearray((256 << 10) + 71)
            sparse[-71:] = read_bytes[:71]
            with (mnt / 'sparse').open('xb', buffering=0) as f:
                f.seek(256 << 10)
                assert f.write(sparse[-71:]) == 71
                os.fsync(f.fileno())
            with (mnt / 'sparse').open('rb', buffering=0) as f:
                os.posix_fadvise(f.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                assert os.pread(f.fileno(), 4096, 0) == bytes(4096)
                assert os.pread(f.fileno(), 4096, 256 << 10) == sparse[-71:]
            assert not read_trace.exists()
            print('buffered sparse hole and short tail returned exact without READ worker calls', flush=True)
        dirfd = os.open(mnt, os.O_DIRECTORY | os.O_RDONLY)
        os.fsync(dirfd)
        os.close(dirfd)
        if range_edit:
            command(cli, 'snapshot', 'create', f'{name}@before')
        for n in names:
            fd = os.open(mnt / n, os.O_RDWR)
            fds.append(fd)
            if range_edit:
                if claim_case and n == 'edited':
                    # Hold an earlier ordinary claim, without touching the
                    # disjoint file used by the independent READ probe.
                    accepted_fd = os.open(mnt / 'accepted', os.O_RDWR)
                    assert os.pwrite(accepted_fd, b'!', edit_at) == 1
                    assert os.pread(accepted_fd, 1, edit_at) == b'!'
                    fds.append(accepted_fd)
                elif claim_case:
                    payloads[n] = before_edit[:edit_at] + b'!' + before_edit[edit_at + 1:]
                    continue
                if claim_short:
                    before_refusal = choices()
                    for _ in range(2):
                        try:
                            os.pwrite(fd, replacement, edit_at)
                        except OSError as exc:
                            assert exc.errno == errno.ENOSPC, exc
                        else:
                            raise AssertionError('unfunded overwrite succeeded')
                        assert choices() == before_refusal
                        assert os.pread(fd, len(replacement), edit_at) == before_edit[edit_at:edit_at + len(replacement)]
                        assert os.pread(accepted_fd, 1, edit_at) == b'!'
                    payloads[n] = before_edit
                else:
                    edit = bytes(b ^ 0x55 for b in replacement) if n == 'second' else replacement
                    assert os.pwrite(fd, edit, edit_at) == len(edit)
                    payloads[n] = before_edit[:edit_at] + edit + before_edit[edit_at + len(edit):]
            else:
                assert os.write(fd, payloads[n]) == len(payloads[n])
        read_fd = os.open(mnt / 'committed', os.O_RDONLY | (0 if buffered else os.O_DIRECT)) if check_read else None
        if read_fd is not None:
            fds.append(read_fd)
        if buffered:
            assert not fcntl.fcntl(read_fd, fcntl.F_GETFL) & os.O_DIRECT
            os.posix_fadvise(read_fd, 0, 0, os.POSIX_FADV_RANDOM)
            assert os.pread(read_fd, 4096, 4096) == read_bytes[4096:8192]
            if mode == 'park-read-buffered':
                assert len(read_trace.read_text().splitlines()) == 2
                read_trace.unlink()
            else:
                assert not read_trace.exists()
        if mode == 'park-read-pages' or range_edit:
            import mmap
            with mmap.mmap(-1, 4096) as page:
                assert os.preadv(read_fd, (page,), 4096) == 4096
                assert page[:] == read_bytes[4096:8192]
            assert len(read_trace.read_text().splitlines()) == 4
            read_trace.unlink()
        prior = choices()
        if prefix_stage:
            assert read_page(peer_fd, 4096) == peer_bytes[4096:8192]
            peer_log.unlink(missing_ok=True)
            # Witness is written before the coalesced append. Observe the
            # bytes named by that append (and the predecessor tail guard).
            prefix_arm.touch(exist_ok=False)
        arm.touch(exist_ok=False)
        sync_pid = os.fork()
        if sync_pid == 0:
            child_sync(accepted_fd if claim_short else fds[0])
        if read_bad:
            _, status = os.waitpid(sync_pid, 0)
            sync_pid = None
            assert os.waitstatus_to_exitcode(status) == 12, status
            assert not reached.exists() and choices() == prior
            lines = (root / 'owner-preads').read_text().splitlines()
            assert any(line.endswith(' corrupt') for line in lines), lines
            print(f'corrupt retained owner read: EIO, no selector handoff; {lines}', flush=True)
            owner.kill()
            owner.wait(timeout=10)
            command('umount', '--lazy', '--no-canonicalize', mnt)
            for fd in fds:
                with contextlib.suppress(OSError):
                    os.close(fd)
            fds.clear()
            wait_worker_detaches_claim()
            owner = mount(read_only=True, recovery=True)
            with (mnt / names[0]).open('rb') as stable:
                assert stable.read() == before_edit
            owner.kill()
            assert owner.wait(timeout=10) == -signal.SIGKILL
            if mounted():
                command('umount', '--lazy', '--no-canonicalize', mnt)
            print('cold reopen returned exact predecessor after retained read failure', flush=True)
            raise SystemExit(0)
        if prefix_stage:
            until(prefix_held.is_file)
            if prefix_stage == 'append':
                count, where = prefix_held.read_text().strip().split()
                assert where.startswith('tidefs-write-') == hosted_prepare, where
                assert (int(count) > 256 * 1024) == hosted_pair
                print(f'{where} held before {count}-byte prepared append', flush=True)
            else:
                where = prefix_held.read_text().strip()
                assert where.startswith('tidefs-write-') == hosted_prepare, where
                print(f'{where} held after append and tail check, before prepare fdatasync', flush=True)
            assert not reached.exists() and choices()[:2] == prior[:2]
            assert choices()[2] != prior[0], 'prepare witness was not written'
            same_pid, same_source = start_page_probe(read_fd)
            probe = same_pid
            try:
                peer_pid, peer_source = start_page_probe(peer_fd)
                try:
                    assert select.select([peer_source], [], [], 3)[0], 'no cross-Pool READ reply'
                    assert os.read(peer_source, 8192) == peer_bytes[8192:12288]
                    print('other Pool returned the exact direct page during prepare; shared READ transfers: '
                          + ('; '.join(peer_log.read_text().splitlines()) if peer_log.exists() else 'none observed'), flush=True)
                finally:
                    # The child inherited the edited writable descriptor.
                    # Wait after selection; exit can block in FUSE_FLUSH.
                    os.close(peer_source)
                if hosted_prepare:
                    assert select.select([same_source], [], [], 3)[0], 'same Pool did not answer during hosted prepare'
                    assert os.read(same_source, 8192) == read_bytes[8192:12288]
                    assert [tuple(map(int, row.split()[1:])) for row in read_trace.read_text().splitlines()] == [(96, 96), (4096, 4096)]
                    assert not reached.exists() and os.waitpid(sync_pid, os.WNOHANG) == (0, 0)
                    assert choices()[:2] == prior[:2] and not prefix_release.exists()
                    print('same-Pool read completed exact shared READ transfers while prepare and original fsync were parked', flush=True)
                else:
                    ready = bool(select.select([same_source], [], [], .25)[0])
                    if ready or read_trace.exists():
                        result = os.read(same_source, 8192) if ready else b''
                        detail = 'exact' if result == read_bytes[8192:12288] else repr(result[:32])
                        raise AssertionError((prefix_stage, ready, len(result), detail, read_trace.read_text() if read_trace.exists() else 'no worker reads'))
                    assert not reached.exists() and os.waitpid(sync_pid, os.WNOHANG) == (0, 0)
                    print('same-Pool read had no kernel reply or shared READ transfer under owner hold', flush=True)
                if prefix_cut:
                    witness_only = choices()
                    if hosted_worker_loss:
                        worker.kill()
                        assert worker.wait(timeout=6) == -signal.SIGKILL
                        assert os.waitstatus_to_exitcode(os.waitpid(sync_pid, 0)[1]) == 14
                        sync_pid = None
                        print('prepare worker loss returned EIO and fenced retry', flush=True)
                    elif hosted_bad:
                        prefix_release.touch(exist_ok=False)
                        until((root / 'bad-prefix-readback').is_file)
                        assert os.waitstatus_to_exitcode(os.waitpid(sync_pid, 0)[1]) == 14
                        sync_pid = None
                        print('corrupt owner readback after host prepare returned EIO and fenced retry', flush=True)
                    owner.kill()
                    assert owner.wait(timeout=6) == -signal.SIGKILL
                    if mounted():
                        command('umount', '--lazy', '--no-canonicalize', mnt)
                    assert not reached.exists() and choices() == witness_only
                    if hosted_owner_loss:
                        assert worker.poll() is None and not prefix_release.exists()
                        attempt = sp.run(import_args(True), capture_output=True, text=True, timeout=6)
                        assert attempt.returncode != 0 and 'still has delegated member I/O in flight' in attempt.stderr, attempt.stderr
                        line, = [line for line in owner_log.read_text().splitlines() if 'pool uuid:' in line]
                        claim = Path('/run/tidefs/import') / line.split()[-1]
                        with claim.open('rb') as exact_claim:
                            def claim_released():
                                try:
                                    fcntl.flock(exact_claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                                except BlockingIOError:
                                    return False
                                fcntl.flock(exact_claim, fcntl.LOCK_UN)
                                return True
                            assert not claim_released()
                            prefix_release.touch(exist_ok=False)
                            until(claim_released)
                        assert worker.poll() is None and not reached.exists()
                        print('queued prepare retains import custody after owner death, until its append terminates', flush=True)
                    for fd in fds:
                        with contextlib.suppress(OSError):
                            os.close(fd)
                    fds.clear()
                    owner = mount(read_only=True, recovery=True)
                    assert all((mnt / n).read_bytes() == before_edit for n in names)
                    assert (mnt / 'committed').read_bytes() == read_bytes
                    assert choices() == witness_only
                    print('prepare cut: no selector handoff; cold import returned exact predecessor', flush=True)
                    raise SystemExit(0)
                prefix_release.touch(exist_ok=False)
                until(reached.is_file)
                if hosted_prepare:
                    assert os.waitpid(sync_pid, os.WNOHANG) == (0, 0)
                    print('same original fsync rearmed on host selector after owner verified prefix', flush=True)
                else:
                    assert select.select([same_source], [], [], 3)[0], 'same read did not resume after prepare'
                    assert os.read(same_source, 8192) == read_bytes[8192:12288]
                    assert [tuple(map(int, row.split()[1:])) for row in read_trace.read_text().splitlines()] == [(96, 96), (4096, 4096)]
                    print('same queued read used shared READ after prepare, while selector and fsync were still parked', flush=True)
            finally:
                os.close(same_source)
        until(reached.is_file)
        if owner_read_case:
            lines = (root / 'owner-preads').read_text().splitlines()
            by_offset = collections.Counter(line.split()[0] for line in lines if line.endswith(' delay'))
            expected = [1, 3] if mode == 'park-small-map-read-control' else [1, 2]
            assert sorted(by_offset.values()) == expected, lines
            print(f'owner 128 KiB pread counts (50 ms delay each): {expected}', flush=True)
            phases = [line for line in owner_log.read_text().splitlines() if line.startswith('TIDEFS_MAPPING_PHASE read_retained_for_birth ')]
            assert len(phases) == 1, phases
            print(phases[0], flush=True)
        if small_map_case:
            lines = owner_log.read_text().splitlines()
            funded = [line for line in lines if line.startswith('TIDEFS_SMALL_MAP funded=')]
            fused = [line for line in lines if line.startswith('TIDEFS_MAPPING_FUSED funded=')]
            assert len(funded) == (2 if hosted_pair else 1) and len(fused) == 1, lines
            assert not any(line.startswith('TIDEFS_SMALL_MAP sealed leaf=') for line in lines)
            print(fused[0], flush=True)
        if claim_case:
            evidence = [line for line in owner_log.read_text().splitlines() if line.startswith('TIDEFS_MAPPING_ADMISSION ')]
            shape = 'flat' if claim_flat else 'fixed'
            charged = 133987 if claim_flat else 142393
            prefix = f'TIDEFS_MAPPING_ADMISSION shape={shape} flat=133987 charge={charged} ceiling={claim_ceiling}'
            wanted = f'{prefix} accepted={str(not claim_short).lower()}'
            assert evidence == [wanted] * (2 if claim_short else 1), evidence
            print(wanted, flush=True)
        if quote:
            evidence = [line for line in owner_log.read_text().splitlines() if line.startswith('TIDEFS_MAPPING_QUOTE ')]
            assert len(evidence) == 1, evidence
            if mode == 'park-quote-unaligned':
                assert evidence == ['TIDEFS_MAPPING_QUOTE skipped=range'], evidence
            else:
                terms = {k: int(v) for k, v in (part.split('=') for part in evidence[0].split()[1:])}
                assert terms['rows'] == range_chunks, terms
                assert terms['current'] == terms['chunk'] + terms['flat'] + terms['checkpoint'], terms
                assert terms['candidate'] == terms['chunk'] + 2 * terms['page'] + terms['file_root'] + terms['checkpoint'], terms
                assert terms['held'] - terms['current'] == 40, terms
                assert terms['candidate'] - terms['held'] == 8486 - 40 * range_chunks, terms
            print(evidence[0], flush=True)
        assert os.waitpid(sync_pid, os.WNOHANG) == (0, 0)
        candidate = choices()
        if case == 'early-loss':
            assert candidate[:2] == prior[:2] and candidate[2] != prior[0]
            print('shared WRITE worker held before either normal write; both prior copies exact', flush=True)
        else:
            assert candidate[0] == candidate[1] == candidate[2] != prior[0]
            print('shared WRITE worker holds both new normal copies before barrier; original fsync pending', flush=True)
        if buffered:
            assert os.pread(read_fd, 4096, 4096) == read_bytes[4096:8192]
            assert not read_trace.exists()
            print('buffered kernel cache hit while WRITE held: exact, no worker reads', flush=True)
        if check_read and not prefix_stage:
            probe_r, probe_w = os.pipe()
            probe = os.fork()
            if probe == 0:
                os.close(probe_r)
                libc = ctypes.CDLL(None, use_errno=True)
                libc.posix_memalign.argtypes = [ctypes.POINTER(ctypes.c_void_p), ctypes.c_size_t, ctypes.c_size_t]
                libc.pread.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int64]
                libc.pread.restype = ctypes.c_ssize_t
                page = ctypes.c_void_p()
                assert libc.posix_memalign(ctypes.byref(page), 4096, 4096) == 0
                n = libc.pread(read_fd, page, 4096, 8192)
                result = ctypes.string_at(page, n) if n >= 0 else str(ctypes.get_errno()).encode()
                with contextlib.suppress(BrokenPipeError):
                    os.write(probe_w, result)
                os._exit(0)
            os.close(probe_w)
            try:
                if park:
                    assert select.select([probe_r], [], [], 3)[0], 'no direct READ reply'
                    result = os.read(probe_r, 8192)
                    rows = read_trace.read_text().splitlines() if read_trace.exists() else []
                    assert choices() == candidate and os.waitpid(sync_pid, os.WNOHANG) == (0, 0)
                    if mode == 'park-read-buffered-control':
                        assert result in {str(e).encode() for e in (errno.EBUSY, errno.EIO)} and not rows, (result, rows)
                        print(f'buffered kernel cache miss without opt-in: {errno.errorcode[int(result)]}, no worker reads', flush=True)
                    elif mode == 'park-read-pages' or buffered or range_edit:
                        assert result == read_bytes[8192:12288], (len(result), result[:16])
                        assert [tuple(map(int, row.split()[1:])) for row in rows] == [(96, 96), (4096, 4096)], rows
                        print(f'warm FUSE page used two READ ranges / 4192 bytes while disjoint fsync remained parked; buffered={buffered}', flush=True)
                    elif mode == 'park-read':
                        assert result == read_bytes[8192:12288], (len(result), result[:16])
                        assert len(rows) == 4 and all(int(row.split()[2]) == int(row.split()[1]) for row in rows), rows
                        print('exact unbuffered 4096-byte FUSE read, four member preads on shared READ, original fsync still pending', flush=True)
                    else:
                        assert result == str(errno.EIO).encode(), (len(result), result[:16])
                        if mode == 'park-read-loss':
                            assert read_worker.wait(timeout=3) == 196 and len(rows) == 3, rows
                        else:
                            assert read_worker.poll() is None and len(rows) == 4, rows
                        print(f'{mode}: no bytes returned; the original fsync remains pending', flush=True)
                    print('READ ranges: ' + '; '.join(rows), flush=True)
                else:
                    assert not select.select([probe_r], [], [], .25)[0] and not read_trace.exists()
                    print('same binary with parking disabled: no direct READ result or host READ pread during hold', flush=True)
            finally:
                os.close(probe_r)
        elif not prefix_stage and (park or mode == 'join-control'):
            # This exact kernel STATFS enters the same mount but does not
            # authorize another publication. Avoid a page-cache false positive.
            probe_r, probe_w = os.pipe()
            probe = os.fork()
            if probe == 0:
                os.close(probe_r)
                try:
                    os.fstatvfs(fds[1])
                except OSError as exc:
                    outcome = b'B' if exc.errno == errno.EBUSY else b'E'
                else:
                    outcome = b'S'
                # Process exit calls FUSE_FLUSH on inherited open files. Only
                # the independent callback, not exit cleanup, is the probe.
                with contextlib.suppress(BrokenPipeError):
                    os.write(probe_w, outcome)
                os._exit(0)
            os.close(probe_w)
            try:
                if park:
                    assert select.select([probe_r], [], [], 3)[0], 'no independent statfs reply'
                    assert os.read(probe_r, 1) == b'B'
                    assert os.waitpid(sync_pid, os.WNOHANG) == (0, 0) and choices() == candidate
                    print('same mount returns EBUSY to independent statfs before releasing original', flush=True)
                else:
                    assert not select.select([probe_r], [], [], .25)[0]
                    print('identical binary without park stays in original fsync callback', flush=True)
            finally:
                os.close(probe_r)
        if case == 'release':
            release.touch(exist_ok=False)
            arm.unlink()
        elif case == 'owner-loss':
            owner.kill()
            assert owner.wait(timeout=6) == -signal.SIGKILL
            if mounted():
                command('umount', '--lazy', '--no-canonicalize', mnt)
            assert worker.poll() is None and not release.exists()
            attempt = sp.run(import_args(True), capture_output=True, text=True, timeout=6)
            assert attempt.returncode != 0 and 'still has delegated member I/O in flight' in attempt.stderr, attempt.stderr
            claim, = [p for p in Path('/run/tidefs/import').iterdir() if len(p.name) == 32]
            with claim.open('rb') as exact_claim:
                def available():
                    try:
                        fcntl.flock(exact_claim, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    except BlockingIOError:
                        return False
                    fcntl.flock(exact_claim, fcntl.LOCK_UN)
                    return True

                assert not available()
                assert choices() == candidate
                print('replacement import denied after owner death while WRITE worker held exact claim', flush=True)
                release.touch(exist_ok=False)
                arm.unlink()
                until(available)
                assert worker.poll() is None
        elif case not in ('timeout', 'interrupt'):
            worker.kill()
            assert worker.wait(timeout=6) == -signal.SIGKILL
        if case == 'interrupt':
            os.kill(sync_pid, signal.SIGUSR1)
        if case in ('timeout', 'interrupt'):
            started = time.monotonic()
            # No kernel traffic to wake collection. Real worker retains its
            # import claim before final sync until explicitly released.
            def collected_original():
                pid, status = os.waitpid(sync_pid, os.WNOHANG)
                if pid:
                    assert status == 0, status
                return pid
            until(collected_original, timeout=38 if case == 'timeout' else 5)
            assert worker.poll() is None and not release.exists() and choices() == candidate
            if case == 'interrupt':
                print('kernel interrupt returned EINTR before release; same fd retry fenced with EIO', flush=True)
            else:
                assert time.monotonic() - started > 20
                print('absolute selector deadline woke the original reply without worker exit or new input', flush=True)
            release.touch(exist_ok=False)
            arm.unlink()
            waited, status = sync_pid, 0
        else:
            waited, status = os.waitpid(sync_pid, 0)
        if probe is not None:
            assert os.waitpid(probe, 0)[1] == 0
            probe = None
        if prefix_stage:
            assert os.waitpid(peer_pid, 0)[1] == 0
            peer_pid = None
            os.close(peer_fd)
            peer_fd = None
            command(cli, 'pool', 'export', peer_name)
            assert peer_owner.wait(timeout=12) == 0
        sync_pid = None
        assert waited and status == 0, status
        if claim_reuse:
            # Keep the same owner and the exact same edit and limit. Only
            # the earlier claim has advanced through the selected root.
            selected_peer = choices()
            assert os.pwrite(fds[0], replacement, edit_at) == len(replacement)
            os.fsync(fds[0])
            assert choices() != selected_peer
            payloads['edited'] = before_edit[:edit_at] + replacement + before_edit[edit_at + len(replacement):]
            evidence = [line for line in owner_log.read_text().splitlines() if line.startswith(prefix)]
            assert evidence == [wanted, wanted, f'{prefix} accepted=true'], evidence
            print('same owner accepted the identical previously refused write after the peer checkpoint', flush=True)
        if case == 'release':
            for fd in fds:
                os.fsync(fd)
            while fds:
                os.close(fds.pop())
            command(cli, 'pool', 'export', name)
            assert owner.wait(timeout=12) == 0
        else:
            assert choices() == candidate, 'failed sync or local retry changed selector'
            if owner.poll() is None:
                owner.kill()
                assert owner.wait(timeout=6) == -signal.SIGKILL
            if mounted():
                command('umount', '--lazy', '--no-canonicalize', mnt)
            while fds:
                with contextlib.suppress(OSError):
                    os.close(fds.pop())
            if case in ('timeout', 'interrupt'):
                wait_worker_detaches_claim()
        owner = mount(read_only=True)
        assert sorted(f.name for f in mnt.iterdir()) == sorted(names + (['committed'] if check_read else []) + (['sparse'] if buffered else []))
        if buffered:
            assert (mnt / 'sparse').read_bytes() == sparse
        if check_read:
            assert (mnt / 'committed').read_bytes() == read_bytes
        seen = {n: (mnt / n).read_bytes() for n in names}
        # Process cuts do not clear the device cache. A prepared witness
        # alone keeps the predecessor; visible normal writes name the successor.
        expected = (dict.fromkeys(names, before_edit if range_edit else b'')
                    if case == 'early-loss' else payloads)
        assert seen == expected, {n: (len(seen[n]), hashlib.sha256(seen[n]).hexdigest()) for n in names}
        if range_edit:
            with (mnt / 'edited').open('rb', buffering=0) as reopened:
                assert os.fstat(reopened.fileno()).st_size == len(before_edit)
                assert os.pread(reopened.fileno(), 4096, edit_at - 4096) == before_edit[edit_at - 4096:edit_at]
                assert os.pread(reopened.fileno(), 4096, edit_at + 4096) == before_edit[edit_at + 4096:edit_at + 8192]
                assert os.pread(reopened.fileno(), 4096, len(before_edit)) == b''
            print('mounted aligned overwrite: exact current bytes, neighbors, size and EOF', flush=True)
        command(cli, 'pool', 'export', name)
        assert owner.wait(timeout=12) == 0
        print(f'{mode}: original terminal result and byte-exact cold reopen', flush=True)
        if small_map_case and case == 'release':
            selected = choices()
            previous = bin_dir / 'tidefsctl-previous'
            args = import_args(True)
            refused = sp.run([previous, *args[1:]], capture_output=True, text=True, timeout=8)
            assert refused.returncode != 0 and not mounted() and choices() == selected, refused
            assert 'format version incompatible' in refused.stderr, refused.stderr
            print('previous format reader refused the selected Pool without changing selectors', flush=True)
        if range_edit:
            if case != 'release':
                # Read-only inspection leaves an ACTIVE label unchanged.
                # Let the normal writable recovery owner export it before
                # trying the offline snapshot mount. Keep the pre-recovery
                # byte check above independent of this step.
                owner = mount(recovery=True)
                assert {n: (mnt / n).read_bytes() for n in names} == expected
                command(cli, 'pool', 'export', name)
                assert owner.wait(timeout=12) == 0
            with (root / 'snapshot.log').open('xb') as log:
                owner = sp.Popen([cli, 'snapshot', 'export', f'{name}@before', mnt, '--devices', disk],
                                 stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
            until(lambda: owner.poll() is not None or mounted(), timeout=20)
            assert owner.poll() is None, (root / 'snapshot.log').read_text()
            assert os.statvfs(mnt).f_flag & os.ST_RDONLY
            assert sorted(p.name for p in mnt.iterdir()) == sorted(names + ['committed'])
            if claim_case:
                assert (mnt / 'accepted').read_bytes() == before_edit
            assert (mnt / 'edited').read_bytes() == before_edit
            if hosted_pair:
                assert (mnt / 'second').read_bytes() == before_edit
            assert (mnt / 'committed').read_bytes() == read_bytes
            command('umount', '--no-canonicalize', mnt)
            assert owner.wait(timeout=15) == 0
            print('retained snapshot exported read-only: exact predecessor and disjoint file', flush=True)
    except Exception:
        for log in (owner_log, root / 'cold.log', root / 'recover.log', root / 'snapshot.log'):
            if log.exists():
                print(log.read_text(), file=sys.stderr)
        raise
    finally:
        if prefix_stage:
            prefix_release.touch(exist_ok=True)
            if peer_owner is not None and peer_owner.poll() is None:
                peer_owner.kill()
                peer_owner.wait(timeout=6)
            if mounted(peer_mount):
                command('umount', '--lazy', '--no-canonicalize', peer_mount)
            if peer_fd is not None:
                with contextlib.suppress(OSError):
                    os.close(peer_fd)
            if peer_disk is not None:
                assert peer_disk.stat().st_rdev == peer_dev
                assert command('losetup', '-n', '-O', 'BACK-FILE', peer_disk).endswith(f'/{name}/peer-member')
                command('losetup', '-d', peer_disk)
        release.touch(exist_ok=True)
        if worker is not None and worker.poll() is None:
            worker.kill()
            worker.wait(timeout=6)
        if read_worker is not None and read_worker.poll() is None:
            read_worker.kill()
            read_worker.wait(timeout=6)
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=6)
        if mounted():
            command('umount', '--lazy', '--no-canonicalize', mnt)
        for pending in (sync_pid, probe, peer_pid):
            if pending is not None:
                with contextlib.suppress(ProcessLookupError):
                    os.kill(pending, signal.SIGKILL)
                with contextlib.suppress(ChildProcessError):
                    os.waitpid(pending, 0)
        for fd in fds:
            with contextlib.suppress(OSError):
                os.close(fd)
        assert disk.stat().st_rdev == disk_id
        command('losetup', '-d', disk)
