#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check volume snapshot identity across recreation, rename, promotion or mirror damage."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import sys
import tempfile
from threading import Event
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
case = parser.add_mutually_exclusive_group()
case.add_argument('--expect-name-reuse', action='store_true', help='negative control on the old package')
case.add_argument('--promote-mirror', action='store_true',
                  help='check a mirrored clone after promotion and source snapshot deletion')
case.add_argument('--equal-payload-scrub', action='store_true',
                  help='isolate mirror faults in a file and an equal page shared by a volume and snapshot')
case.add_argument('--dirty-window', action='store_true',
                  help='check a shared file and volume budget on an isolated host')
case.add_argument('--file-grant', choices=('balanced', 'uneven', 'mirror-first', 'mirror-last', 'mirror-wide', 'mirror-large',
                                       'mirror-stream', 'mirror-late', 'mirror-loss', 'mirror-busy'),
                  help='spend a file reservation alongside a named ublk volume and snapshot')
case.add_argument('--rename-boundary', choices=('mounted', 'offline'),
                  help='refuse a 256-byte snapshot component and accept 255 bytes')
case.add_argument('--volume-first', choices=('explicit', 'mount'),
                  help='retain a standalone volume and clone across root filesystem creation')
args = parser.parse_args()
if not __debug__:
    parser.error('run without -O: assertions check the installed CLI and block I/O')
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
original = b'S' * 4096
modified = b'W' * 4096
owner_loss = args.file_grant == 'mirror-loss'
late_grant = owner_loss or args.file_grant == 'mirror-late'
stream = late_grant or args.file_grant == 'mirror-stream'
if stream or args.file_grant in ('mirror-wide', 'mirror-large'):
    size = 1280 if stream else {'mirror-wide': 128, 'mirror-large': 256}[args.file_grant]
    original = hashlib.shake_256(b'saved volume').digest(size << 10)
    modified = hashlib.shake_256(b'live volume').digest(len(original))


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p


def wait_until(predicate, proc, log):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        assert proc.poll() is None, log.read_text()
        found = predicate()
        if found:
            return found
        time.sleep(.025)
    raise AssertionError(log.read_text())


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=20)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=10)
            raise


def history(root):
    pool = 'qasnap' + secrets.token_hex(4)
    mnt = root / 'mount'
    mnt.mkdir()
    source, renamed = f'{pool}/source', f'{pool}/renamed'
    snapshot = f'{source}@saved'
    mirror_grant = args.file_grant and args.file_grant.startswith('mirror-')
    if args.dirty_window:
        sizes = (256,)
    elif mirror_grant:
        sizes = (160, 160)
    elif args.file_grant:
        sizes = (256, 192, 192) if args.file_grant == 'balanced' else (512, 64, 64)
    else:
        mirror = args.promote_mirror or args.equal_payload_scrub or args.volume_first
        sizes = (128, 128) if mirror else (128,)
    images = [root / name for name in ('member', 'peer', 'third')[:len(sizes)]]
    for image, size in zip(images, sizes):
        with image.open('xb') as f:
            f.truncate(size << 20)
    members = ('--devices', *images)
    redundancy = ('--redundancy', 'replicated=2') if len(images) > 1 else ()
    if args.volume_first:
        root_key = env.pop('TIDEFS_ROOT_AUTHENTICATION_KEY_HEX')
    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *redundancy, *members)
    source_id = json.loads(ctl('volume', 'create', source, '--size', '8M', '--json', *members).stdout)['id']

    @contextmanager
    def imported(phase, *, lose_owner=False):
        log = root / (phase + '.owner.log')
        with log.open('wb') as out:
            proc = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mnt,
                             *members], env=env, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        try:
            wait_until(lambda: os.path.ismount(mnt), proc, log)
            yield proc
            if lose_owner:
                assert proc.returncode == -signal.SIGKILL, log.read_text()
                return
            ctl('pool', 'export', pool)
            assert proc.wait(timeout=20) == 0 and not os.path.ismount(mnt), log.read_text()
        finally:
            stop(proc)
            # stat can fail on a disconnected FUSE mount.
            if (lose_owner and proc.returncode == -signal.SIGKILL) or os.path.ismount(mnt):
                sp.run(['umount', mnt], check=True, timeout=10)

    @contextmanager
    def attach(target, standalone=False, *, lose_owner=False):
        log = root / 'attach.log'
        cmd = ('block', 'attach', target, *members) if standalone else ('volume', 'attach', target)
        with log.open('wb') as out:
            proc = sp.Popen([cli, *cmd, '--queue-depth', '8'], env=env,
                            stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)

        def find_disk():
            p = sp.run([cli, 'pool', 'status', pool, '--json'], env=env, text=True,
                       capture_output=True, timeout=10)
            if p.returncode != 0:
                return None
            for attachment in json.loads(p.stdout).get('block_attachments', []):
                if attachment['volume'] == target.split('/', 1)[1] and attachment.get('device'):
                    disk = Path(attachment['device'])
                    if disk.is_block_device():
                        return disk
            return None

        try:
            disk = wait_until(find_disk, proc, log)
            yield disk
            if lose_owner:
                assert proc.wait(timeout=20) > 0, log.read_text()
                return
            if standalone:
                ctl('pool', 'export', pool)
            else:
                ctl('volume', 'detach', target)
            assert proc.wait(timeout=20) == 0, log.read_text()
            assert not disk.exists(), disk
        finally:
            stop(proc)

    def write(disk, data, offset=0):
        with disk.open('r+b', buffering=0) as f:
            f.seek(offset)
            assert f.write(data) == len(data)
            os.fsync(f.fileno())

    def check(data, disk):
        with disk.open('rb', buffering=0) as f:
            assert f.read(len(data) + 4096) == data + bytes(4096), disk

    def describe(target):
        report = json.loads(ctl('snapshot', 'get', target, 'all', '--json').stdout)
        assert report['ok'], report
        return {row['property']: row['value'] for row in report['items']}

    def list_snapshots():
        return ctl('snapshot', 'list', pool).stdout

    def cut(target):
        ctl('snapshot', 'create', target)
        return describe(target)

    def catalog():
        listing = json.loads(ctl('dataset', 'list', '--pool', pool, '--json').stdout)
        return sorted((row['name'], row['id']) for row in listing['items'] if row['name'] != pool)

    def hashes():
        result = []
        for path in images:
            with path.open('rb') as f:
                result.append(hashlib.file_digest(f, 'sha256').digest())
        return result

    if args.dirty_window:
        # Never change an existing service's policy. Require a disposable
        # guest with its own empty /run before creating this Pool (below).
        mib = 1 << 20
        span = 64 << 10
        pages = [hashlib.shake_256(bytes([i])).digest(mib) for i in range(8)]

        def expect_used(n):
            end = time.monotonic() + 15
            last = None
            while time.monotonic() < end:
                result = sp.run([cli, 'pool', 'status', pool, '--json'], env=env,
                                capture_output=True, timeout=10)
                if result.returncode == 0:
                    last = json.loads(result.stdout)['pool_dirty']
                    assert last['limit_bytes'] == 4 * mib, last
                    assert 0 <= last['current_bytes'] <= 4 * mib, last
                    if last['current_bytes'] == n * mib:
                        return
                time.sleep(.025)
            raise AssertionError((last, n))

        def put(fd, data, at):
            with mmap.mmap(-1, span) as buf:
                for i in range(0, len(data), span):
                    buf[:] = data[i:i+span]
                    assert os.pwrite(fd, buf, at + i) == span

        def verify(fd, data, at):
            with mmap.mmap(-1, span) as buf:
                for i in range(0, len(data), span):
                    assert os.preadv(fd, [buf], at + i) == span
                    assert buf[:] == data[i:i+span], (at, i)

        with imported('dirty'), attach(source) as disk:
            flags = os.O_DIRECT | os.O_RDWR | os.O_NOFOLLOW
            with os.fdopen(os.open(disk, flags), 'r+b', buffering=0) as dev:
                for i in range(2):
                    file = mnt / str(i)
                    with file.open('xb') as new:
                        os.fsync(new.fileno())
                    with os.fdopen(os.open(file, flags), 'r+b', buffering=0) as f:
                        base = i * 2 * mib
                        expected, first, replacement, last = pages[i*4:i*4+4]
                        a = (f.fileno(), expected, 0)
                        b = (dev.fileno(), first, base)
                        expect_used(0)
                        for n, op in enumerate((a, b) if i == 0 else (b, a), start=1):
                            put(*op)
                            expect_used(n)
                        put(dev.fileno(), replacement, base)
                        expect_used(2)
                        verify(*a)
                        verify(dev.fileno(), replacement, base)
                        # Reach the shared soft mark. Neither writer is at
                        # 3 MiB by itself. Keep both open, no client FLUSH.
                        put(dev.fileno(), last, base + mib)
                        expect_used(1)
                        verify(*a)
                        verify(dev.fileno(), replacement + last, base)
                        os.fsync(dev.fileno())
                        expect_used(1)
                        os.fsync(f.fileno())
                        expect_used(0)
                        print('SHARED-DIRTY', i, '0 1 2 2 1 1 0 MiB', flush=True)
        with imported('recovery'), attach(source) as disk:
            expect_used(0)
            with disk.open('rb', buffering=0) as dev:
                for i in range(2):
                    assert (mnt / str(i)).read_bytes() == pages[4*i]
                    for image in pages[4*i+2:4*i+4]:
                        assert dev.read(mib) == image
                assert dev.read(4096) == bytes(4096)
            expect_used(0)
        print('SHARED-DIRTY-PASS', flush=True)
        return

    if args.volume_first:
        clone = f'{pool}/copy'
        nested = f'{pool}/root/copy'
        with attach(source, standalone=True) as disk:
            write(disk, original)
        ctl('snapshot', 'create', snapshot, *members)
        ctl('snapshot', 'clone', 'create', clone, snapshot, *members)
        with attach(clone, standalone=True) as disk:
            check(original, disk)
            write(disk, modified)
        before = hashes()
        listing = json.loads(ctl('dataset', 'list', '--pool', pool, '--json', *members).stdout)
        assert sorted(row['name'] for row in listing['items']) == sorted((source, snapshot, clone)), listing
        refused = ctl('snapshot', 'clone', 'create', nested, snapshot, *members, expected=1)
        assert 'parent dataset not found' in refused.stderr, refused
        assert hashes() == before

        env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = root_key
        if args.volume_first == 'explicit':
            ctl('filesystem', 'create', pool, '--no-mount', *members)
        with imported('first-root'):
            ctl('snapshot', 'clone', 'create', nested, snapshot)
            rows = catalog()
            captured = describe(snapshot)
            assert captured['snapshot.source_guid'] == source_id, captured
            ids = dict(rows)
            assert ids[source] == source_id and ids[snapshot] == captured['identity.guid'], rows
            assert {name for name, _ in rows} == {source, snapshot, clone, nested}, rows
            assert len({identity for _, identity in rows}) == len(rows) == 4, rows
            with (mnt / 'guard').open('xb') as f:
                f.write(b'root')
                f.flush()
                os.fsync(f.fileno())
        with imported('reopened'):
            assert (mnt / 'guard').read_bytes() == b'root'
            assert catalog() == rows and describe(snapshot) == captured
            for name, expected in ((source, original), (clone, modified), (nested, original)):
                with attach(name) as disk:
                    check(expected, disk)
        print('VOLUME-FIRST-PASS', args.volume_first, rows, flush=True)
        return

    if args.file_grant:
        path = mnt / 'reserved'
        clone = f'{pool}/copy'
        step = 1 << 20
        length = (20 if mirror_grant else 80) * step
        grain = 16384 if mirror_grant else step

        def chunk(offset):
            return hashlib.shake_256(b'fill-distinct-' + str(offset).encode()).digest(step)

        def check_size():
            st = path.stat()
            assert st.st_size == length and (length or st.st_blocks == 0), st

        def convert(start=0, limit=None):
            assert start % step == 0 and (limit is None or limit % step == 0)
            # Keep short returns separate from synced bytes. Report errors
            # after checking both carriers on the next import.
            returned = synced = start
            try:
                with path.open('r+b', buffering=0) as f:
                    for off in range(start, length if limit is None else limit, step):
                        block = chunk(off)
                        for end in range(off + grain, off + step + 1, grain):
                            while returned < end:
                                n = os.pwrite(f.fileno(), block[returned - off:end - off], returned)
                                assert n > 0, returned
                                returned += n
                            os.fsync(f.fileno())
                            synced = returned
            except OSError as e:
                return returned, synced, e
            return returned, synced, None

        def reserved():
            return json.loads(ctl('fs', 'get', pool, 'space.reserved', '--json').stdout)['value']

        def verify_file(returned, synced):
            check_size()
            with path.open('rb', buffering=0) as f:
                for off in range(0, synced, step):
                    n = min(step, synced - off)
                    assert f.read(n) == chunk(off)[:n], off
                for off in range(returned, length, step):
                    n = min(step, length - off)
                    assert os.pread(f.fileno(), n, off) == bytes(n), off

        def verify_volume(disk, *prefixes):
            with disk.open('rb', buffering=0) as f:
                first = f.read(len(original))
                assert first in prefixes, disk
                for off in range(len(original), 8 * step, step):
                    n = min(step, 8 * step - off)
                    assert f.read(n) == bytes(n), (disk, off)
                assert not f.read(1), disk
                return first

        def convert_with_reads(fd):
            # Keep the same direct descriptor open. A separate reader must
            # see the overwrite both before and after any early writeback.
            stop_reads = Event()

            def read_live():
                count = 0
                with mmap.mmap(-1, len(modified)) as buf:
                    while not stop_reads.is_set():
                        assert os.preadv(fd, [buf], 0) == len(buf)
                        assert buf[:] == modified, count
                        count += 1
                        stop_reads.wait(.010)
                return count

            with ThreadPoolExecutor(max_workers=1) as reader:
                reads = reader.submit(read_live)
                try:
                    result = convert()
                finally:
                    stop_reads.set()
                count = reads.result()
                print('BLOCK-READS', count, flush=True)
                assert count > 0
                return result

        def reserve_file():
            nonlocal length
            with path.open('xb') as f:
                try:
                    os.posix_fallocate(f.fileno(), 0, length)
                except OSError as e:
                    if e.errno != errno.ENOSPC or args.file_grant != 'uneven':
                        raise
                    length = 0
                os.fsync(f.fileno())
            check_size()
            if mirror_grant:
                assert reserved() == length
            print('FILE-GRANT', args.file_grant, length, flush=True)

        def lose_mounted_owner(owner, fd):
            # Keep the original direct descriptor open. Bound the stale read
            # in a child, as in validation/power-cut's mixed-loss check.
            owner.kill()
            assert owner.wait(timeout=10) == -signal.SIGKILL
            sp.run([sys.executable, '-I', '-c', """
import errno, mmap, os, sys
fd = int(sys.argv[1])
with mmap.mmap(-1, 4096) as page:
    try:
        count = os.preadv(fd, [page], 0)
    except OSError as e:
        if e.errno != errno.EIO:
            raise
        print('RETIRED-DISK EIO')
    else:
        assert count == 0 and os.lseek(fd, 0, os.SEEK_END) == 0, count
        print('RETIRED-DISK ZERO-CAPACITY')
""", str(fd)], check=True, timeout=3, pass_fds=(fd,))

        def spend(disk, owner):
            if not mirror_grant:
                check(original, disk)
                write(disk, modified)
                return convert(), None

            verify_volume(disk, original)
            # Hold the same direct descriptor across all file syncs. Closing
            # it earlier could flush the volume before the intended point.
            fd = os.open(disk, os.O_RDWR | os.O_DIRECT | os.O_NOFOLLOW)
            try:
                with mmap.mmap(-1, len(modified)) as buf:
                    buf[:] = modified
                    if stream:
                        unit = 256 << 10
                        for off in range(0, len(buf), unit):
                            assert os.pwrite(fd, memoryview(buf)[off:off+unit], off) == unit, off
                        buf[:] = original
                        assert os.preadv(fd, [buf], 0) == len(buf) and buf[:] == modified
                    else:
                        assert os.pwrite(fd, buf, 0) == len(buf)
                if late_grant:
                    reserve_file()
                    verify_file(0, 0)
                if owner_loss:
                    # Sync one file write past the old ENOSPC boundary.
                    result = convert(limit=19 * step)
                    assert result == (19 * step, 19 * step, None), result
                    os.fsync(fd)
                    assert reserved() == step
                    lose_mounted_owner(owner, fd)
                    return result, None
                if args.file_grant == 'mirror-first':
                    os.fsync(fd)
                result = convert_with_reads(fd) if args.file_grant == 'mirror-busy' else convert()
                if args.file_grant != 'mirror-first':
                    try:
                        os.fsync(fd)
                    except OSError as e:
                        return result, e
                return result, None
            finally:
                os.close(fd)

        with imported('reserve'):
            with attach(source) as disk:
                write(disk, original)
            captured = cut(snapshot)
            assert captured['snapshot.source_guid'] == source_id
            ctl('snapshot', 'clone', 'create', clone, snapshot)
            rows = catalog()
            if not late_grant:
                reserve_file()

        block_error = shutdown_error = None
        try:
            with imported('convert', lose_owner=owner_loss) as owner:
                if mirror_grant:
                    assert catalog() == rows and describe(snapshot) == captured
                    if late_grant:
                        assert not path.exists() and reserved() == 0
                    else:
                        assert reserved() == length
                        verify_file(0, 0)
                else:
                    check_size()
                with attach(source, lose_owner=owner_loss) as disk:
                    if owner_loss:
                        old_sequence = (Path('/sys/class/block') / disk.name / 'diskseq').read_text()
                    (returned, synced, failure), block_error = spend(disk, owner)
                    print('FILE-CONVERSION', returned, synced, failure, flush=True)
                    if mirror_grant:
                        print('BLOCK-SYNC', args.file_grant, block_error or 'OK', flush=True)
                    if not owner_loss and block_error is None:
                        check(modified, disk)
        except AssertionError as e:
            if block_error is None:
                raise
            # The failed FLUSH can prevent clean detach or export. Check the
            # last acknowledged state before reporting both errors.
            shutdown_error = e
            print('SHUTDOWN-ERROR', str(e), flush=True)
            assert not os.path.ismount(mnt) and not disk.exists()

        def verify_import(phase, expected_label):
            assert catalog() == rows and describe(snapshot) == captured
            if mirror_grant:
                log = root / (phase + '.owner.log')
                labels = [line.split(': ', 1)[1] for line in log.read_text().splitlines()
                          if line.strip().startswith('admitted label state: ')]
                print('MIRROR-IMPORT', labels, flush=True)
                if expected_label:
                    assert labels == [expected_label], labels
            with attach(source) as disk:
                if owner_loss:
                    assert (Path('/sys/class/block') / disk.name / 'diskseq').read_text() != old_sequence
                # Failed sync gives no guarantee which complete image survived.
                allowed = (modified, original) if block_error else (modified,)
                live = verify_volume(disk, *allowed)
            with attach(clone) as disk:
                verify_volume(disk, original)
            verify_file(returned, synced)
            if mirror_grant:
                remaining = reserved()
                print('MIRROR-RECOVERED', 'new' if live == modified else 'old',
                      'reserved', remaining, flush=True)
                if returned == synced:
                    assert remaining == length - synced

        if owner_loss:
            with imported('recover'):
                verify_import('recover', 'ACTIVE')
                print('FILE-RESUME', synced, length - synced, flush=True)
                returned, synced, failure = convert(start=synced)
                print('FILE-CONVERSION', returned, synced, failure, flush=True)

        with imported('verify'):
            expected_label = 'EXPORTED'
            if shutdown_error is not None:
                withheld = 'label export withheld' in (root / 'convert.owner.log').read_text()
                expected_label = 'ACTIVE' if withheld else None
            verify_import('verify', expected_label)
        print('FILE-RECOVERED', synced, 'ZERO-TAIL', length - returned, flush=True)
        if block_error is not None:
            raise block_error from shutdown_error
        if failure is not None:
            raise failure
        assert synced == length
        print('FILE-GRANT-PASS' if length else 'FILE-GRANT-REFUSED-ENOSPC', flush=True)
        return

    if args.equal_payload_scrub:
        page = hashlib.shake_256(b'file and volume scrub control').digest(4096)
        content = mnt / 'content'

        def locate(path):
            with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                positions = set()
                pos = media.find(page)
                while pos >= 0:
                    positions.add(pos)
                    pos = media.find(page, pos + 1)
                return positions

        @contextmanager
        def flip(index, start):
            pos = start + 611
            old = page[611:612]
            with images[index].open('r+b', buffering=0) as f:
                assert os.pread(f.fileno(), 1, pos) == old
                try:
                    assert os.pwrite(f.fileno(), bytes([old[0] ^ 128]), pos) == 1
                    os.fsync(f.fileno())
                    damaged = hashes()
                    assert [i for i in range(2) if damaged[i] != baseline[i]] == [index]
                    yield
                    assert hashes() == damaged
                finally:
                    assert os.pwrite(f.fileno(), old, pos) == 1
                    os.fsync(f.fileno())
            assert hashes() == baseline

        def scrub(fault=None, reverse=False):
            scopes = [('pool', pool), ('volume', source), ('snapshot', snapshot)]
            for kind, name in reversed(scopes) if reverse else scopes:
                failed = fault == ('file' if kind == 'pool' else 'volume')
                p = ctl(kind, 'scrub', name, '--json', expected=int(failed))
                result = json.loads(p.stdout)
                assert result['pass'] is (not failed) and result['repair_attempted'] is False, result
                assert result['pool'] == pool and result['state_source'] == 'live-owner', result
                if kind == 'pool':
                    assert result['blocks_scanned'] > 0 and result['blocks_unreadable'] == int(failed), result
                else:
                    assert result['target'] == name, result
                    if failed:
                        assert 'corrupt target copy' in result['scan_error'], result
                    else:
                        assert result['payloads'] == 1 and result['volume_generation'] > 0, result
                        assert (result['snapshot_generation'] is not None) == (kind == 'snapshot'), result

        with imported('file'):
            with content.open('xb', buffering=0) as f:
                assert f.write(page) == len(page)
                os.fsync(f.fileno())
        # Attribute the first occurrence before the volume owns any payload.
        first = [locate(path) for path in images]
        assert all(len(offsets) == 1 for offsets in first), first
        with imported('volume'):
            with attach(source) as disk:
                write(disk, page)
            captured = cut(snapshot)
        with imported('damage'):
            with attach(source) as disk:
                baseline = hashes()
                scrub()
                for index, path in enumerate(images):
                    both = locate(path)
                    assert len(both) == 2 and first[index] < both, (first[index], both)
                    for fault, offsets in [('file', first[index]), ('volume', both - first[index])]:
                        pos, = offsets
                        with flip(index, pos):
                            scrub(fault, reverse=bool(index))
                        scrub()
                        print('ISOLATED-FAULT', index, fault, flush=True)
                check(page, disk)
        with imported('reopened'):
            assert describe(snapshot) == captured and content.read_bytes() == page
            with attach(source) as disk:
                check(page, disk)
                scrub()
        print('EQUAL-PAYLOAD-SCRUB-PASS', source_id, captured['identity.guid'], flush=True)
        return

    if args.promote_mirror:
        clone = f'{pool}/copy'
        far = 4 << 20  # Separate chunk from the page overwritten by the clone.
        saved, later = b'A' * 4096, b'B' * 4096

        def verify_pages(disk, first, distant):
            check(first, disk)
            with disk.open('rb', buffering=0) as f:
                f.seek(far)
                assert f.read(8192) == distant + bytes(4096), disk

        with imported('promote'):
            with attach(source) as disk:
                write(disk, original)
                write(disk, saved, far)
            captured = cut(snapshot)
            ctl('snapshot', 'clone', 'create', clone, snapshot)
            rows = catalog()
            clone_id, = [ident for name, ident in rows if name == clone]
            assert len({clone_id, source_id, captured['identity.guid']}) == 3
            survivors = sorted([(clone, clone_id), (source, source_id)])
            assert rows == sorted(survivors + [(snapshot, captured['identity.guid'])]), rows
            with attach(clone) as disk:
                verify_pages(disk, original, saved)
                write(disk, modified)
                p = ctl('snapshot', 'clone', 'promote', clone, expected=1)
                assert 'actively exported' in p.stderr, p
            with attach(source) as disk:
                verify_pages(disk, original, saved)
                write(disk, later, far)
            p = ctl('snapshot', 'destroy', snapshot, expected=1)
            assert 'retained by published clone or snapshot lineage' in p.stderr, p
            assert catalog() == rows and describe(snapshot) == captured
            ctl('snapshot', 'clone', 'promote', clone)
            assert catalog() == rows
            ctl('snapshot', 'destroy', snapshot)
            assert catalog() == survivors

        with imported('reopened'):
            assert catalog() == survivors
            with attach(source) as disk:
                verify_pages(disk, original, later)
            with attach(clone) as disk:
                verify_pages(disk, modified, saved)
        print('MIRROR-CLONE-PROMOTION-PASS', source_id, clone_id, flush=True)
        return

    if args.rename_boundary:
        offline = args.rename_boundary == 'offline'
        tag = 's' * 247  # renamed@tag fits in 255 bytes; renamed2@tag does not.

        def verify(target):
            rows = catalog()
            expected = [(target, source_id)]
            for suffix, report in (('@saved', first), ('@' + tag, second)):
                expected.append((target + suffix, report['identity.guid']))
                actual = describe(target + suffix)
                assert actual == {**report, 'snapshot.source': target}, actual
            assert rows == sorted(expected), rows
            with attach(target) as disk:
                check(original, disk)

        def refuse(*devices):
            p = ctl('volume', 'rename', source, renamed + '2', *devices, expected=1)
            assert 'dataset catalog error: invalid dataset name' in p.stderr, p
            assert 'failed to export' not in p.stderr, p

        with imported('seed'):
            first = cut(snapshot)
            with attach(source) as disk:
                write(disk, modified)
            second = cut(source + '@' + tag)
            assert first['snapshot.source'] == second['snapshot.source'] == source
            assert first['snapshot.source_guid'] == second['snapshot.source_guid'] == source_id
            assert len({source_id, first['identity.guid'], second['identity.guid']}) == 3
            assert second['state.generation'] > first['state.generation']
            with attach(source) as disk:
                write(disk, original)
            if not offline:
                refuse()
                verify(source)

        if offline:
            refuse(*members)
        with imported('after-refusal'):
            verify(source)
            if not offline:
                ctl('volume', 'rename', source, renamed)
                verify(renamed)

        if offline:
            ctl('volume', 'rename', source, renamed, *members)
        with imported('after-rename'):
            verify(renamed)
            ctl('snapshot', 'rollback', renamed + '@' + tag)
            with attach(renamed) as disk:
                check(modified, disk)
        print('SNAPSHOT-RENAME-BOUNDARY-PASS', args.rename_boundary, flush=True)
        return

    with imported('first'):
        with attach(source) as disk:
            write(disk, original)
        first = cut(snapshot)
        assert 'source@saved' in list_snapshots()
        ctl('snapshot', 'destroy', snapshot)
        assert 'source@saved' not in list_snapshots()
        ctl('snapshot', 'get', snapshot, 'identity.guid', '--json', expected=1)
        with attach(source) as disk:
            write(disk, modified)
        second = cut(snapshot)
        assert second['state.generation'] > first['state.generation']
        ctl('volume', 'rename', source, renamed)
        after_rename = dict(second)
        after_rename['snapshot.source'] = renamed
        assert describe(renamed + '@saved') == after_rename
        assert 'source@saved' not in list_snapshots()
        with attach(renamed) as disk:
            write(disk, original)

    with imported('reopened'):
        assert describe(renamed + '@saved') == after_rename
        ctl('snapshot', 'rollback', renamed + '@saved')
        assert describe(renamed + '@saved') == after_rename
        with attach(renamed) as disk:
            check(modified, disk)
        ctl('snapshot', 'destroy', renamed + '@saved')
        ctl('volume', 'rename', renamed, source)
        third = cut(snapshot)
        assert third['state.generation'] > second['state.generation']
        ctl('snapshot', 'destroy', snapshot)
        assert 'source@saved' not in list_snapshots()

    ids = first['identity.guid'], second['identity.guid'], third['identity.guid']
    assert all(receipt['snapshot.source_guid'] == source_id for receipt in (first, second, third))
    print('SNAPSHOT-IDS', *ids, flush=True)
    assert source_id not in ids, ids
    assert len(set(ids)) == (1 if args.expect_name_reuse else 3), ids
    print('REPRODUCED-SNAPSHOT-ID-REUSE' if args.expect_name_reuse else 'FRESH-SNAPSHOT-IDS-PASS', flush=True)


if args.dirty_window:
    assert Path('/run').is_mount() and os.geteuid() == 0
    private = Path('/run/tidefs')
    private.mkdir(mode=0o700)
    service = private / 'host-io'
    service.mkdir(mode=0o700)
    with os.fdopen(os.open(service / 'dirty-mib', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'w') as f:
        f.write('4\n')

with tempfile.TemporaryDirectory(prefix='tidefs-volume-snapshot-id-') as scratch:
    history(Path(scratch))
