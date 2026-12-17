# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import errno
import hashlib
import json
import mmap
import os
import re
import secrets
import signal
import subprocess as sp
import sys
import tempfile
import threading
import time
from pathlib import Path


FIRST_FILL_SCHEMA = 1
FILE_BYTES = 4 << 20
FILE_COUNT = 72
FIRST_WRITE_BYTES = 128 << 10
BLOCK_BYTES = 4096
VOLUME_BYTES = 8 << 20
MIXED_FIRST_FLOOR = 257687552
NAMED_POST_FILL_WRITES = 192


def contents(phase, name):
    return hashlib.shake_256(f'{phase}:{name}'.encode()).digest(FILE_BYTES)


def metadata(path):
    info = path.stat()
    return (info.st_ino, info.st_mode, info.st_uid, info.st_gid,
            {name: os.getxattr(path, name) for name in os.listxattr(path)})


def sync(path):
    fd = os.open(path, os.O_RDONLY | (os.O_DIRECTORY if path.is_dir() else 0))
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def diskseq(device):
    try:
        return int((Path('/sys/block') / device.name / 'diskseq').read_text())
    except FileNotFoundError:
        return None


class NamedVolume:
    def __init__(self, cli, ctl, case, env, pool):
        self.cli, self.ctl, self.case, self.env = cli, ctl, case, env
        self.name = pool + '/vol'
        self.baseline = {p.name for p in Path('/sys/block').glob('ublkb*')}
        self.process = self.device = self.sequence = self.worker = None
        self.stopped = threading.Event()
        self.acks = []
        self.failure = None
        self.extents = {0: 0x11, 2 << 20: 0x55}

    def attach(self, phase, member=None, owner_log=None):
        assert self.process is None
        args = ['block', 'attach', self.name]
        if member is not None:
            args += ['--devices', member, '--queue-depth', '8', '--drain-deadline-secs', '5']
        log = self.case / f'{phase}-block.log'
        report = owner_log or log
        start = report.stat().st_size if owner_log is not None else 0
        with log.open('xb') as out:
            self.process = sp.Popen([self.cli, *args], env=self.env, stdout=out,
                                    stderr=sp.STDOUT, stdin=sp.DEVNULL)
        until = time.monotonic() + 25
        while time.monotonic() < until and self.process.poll() is None:
            with report.open('rb') as stream:
                stream.seek(start)
                names = re.findall(rb'^tidefs ublk carrier: serving /dev/(ublkb[0-9]+)$',
                                   stream.read(), re.M)
            if names:
                assert len(names) == 1 and names[0].decode() not in self.baseline, names
                device = Path('/dev') / names[0].decode()
                sequence = diskseq(device)
                if sequence is not None and device.is_block_device():
                    capacity = int(sp.check_output(['blockdev', '--getsize64', device], timeout=10))
                    assert capacity == VOLUME_BYTES, (device, capacity)
                    self.device, self.sequence = device, sequence
                    print('named attached:', phase, device, sequence, capacity, flush=True)
                    return sequence
            time.sleep(.025)
        raise AssertionError(('named attach did not become ready', phase, self.process.poll()))

    def wait_gone(self):
        if self.device is None:
            return
        until = time.monotonic() + 10
        while diskseq(self.device) == self.sequence and time.monotonic() < until:
            time.sleep(.025)
        assert diskseq(self.device) != self.sequence, (self.device, self.sequence)

    def close(self, *, shared=False, killed=False):
        if self.process is None:
            return
        if killed:
            assert self.process.wait(timeout=12) != 0
        elif shared:
            self.ctl('volume', 'detach', self.name)
            assert self.process.wait(timeout=12) in (0, -signal.SIGTERM)
        else:
            self.process.send_signal(signal.SIGTERM)
            assert self.process.wait(timeout=20) == 0
        self.wait_gone()
        self.process = self.device = self.sequence = None

    def seed(self, member):
        self.ctl('volume', 'create', self.name, '--size', str(VOLUME_BYTES), '--devices', member)
        self.attach('seed', member=member)
        with mmap.mmap(-1, BLOCK_BYTES) as page:
            fd = os.open(self.device, os.O_RDWR | os.O_DIRECT)
            try:
                for offset, value in self.extents.items():
                    page[:] = bytes([value]) * BLOCK_BYTES
                    assert os.pwrite(fd, page, offset) == BLOCK_BYTES
                    os.fsync(fd)
            finally:
                os.close(fd)
        self.verify()
        self.close()

    def verify(self):
        expected = bytearray(VOLUME_BYTES)
        for offset, value in self.extents.items():
            expected[offset:offset + BLOCK_BYTES] = bytes([value]) * BLOCK_BYTES
        with mmap.mmap(-1, VOLUME_BYTES) as actual:
            fd = os.open(self.device, os.O_RDONLY | os.O_DIRECT)
            try:
                assert os.preadv(fd, [actual], 0) == VOLUME_BYTES
                assert actual[:] == expected, 'named volume differs from acknowledged image'
            finally:
                os.close(fd)
        print('named exact bytes:', len(expected), hashlib.sha256(expected).hexdigest(), flush=True)

    def overwrite(self, *, count=None):
        stage = 'open'
        try:
            with mmap.mmap(-1, BLOCK_BYTES) as page:
                fd = os.open(self.device, os.O_RDWR | os.O_DIRECT)
                try:
                    counter = 0
                    while not self.stopped.is_set() and (count is None or counter < count):
                        value = 0x80 + counter % 96
                        counter += 1
                        page[:] = bytes([value]) * BLOCK_BYTES
                        begin = time.monotonic_ns()
                        stage = 'pwrite'
                        assert os.pwrite(fd, page, 0) == BLOCK_BYTES
                        stage = 'fsync'
                        os.fsync(fd)
                        self.acks.append((begin, time.monotonic_ns()))
                        self.extents[0] = value
                        if count is None and self.stopped.wait(.025):
                            break
                finally:
                    os.close(fd)
        except Exception as error:
            self.failure = (stage, error)
            print('named overwrite failed:', stage, len(self.acks), repr(error), flush=True)

    def start_overwrites(self):
        self.worker = threading.Thread(target=self.overwrite, daemon=True)
        self.worker.start()

    def stop_overwrites(self):
        if self.worker is not None:
            self.stopped.set()
            self.worker.join(timeout=12)
            assert not self.worker.is_alive(), 'named overwrite stalled'


def check_first_fill(reference, measured):
    roster = measured['lengths']
    if (not isinstance(reference, dict) or reference.keys() != measured.keys()
            or any(reference[k] != measured[k] for k in measured if k != 'lengths')
            or not isinstance(reference['lengths'], dict) or reference['lengths'].keys() != roster.keys()
            or any(type(size) is not int or not 0 <= size <= FILE_BYTES
                   for size in reference['lengths'].values())
            or FILE_BYTES not in reference['lengths'].values()):
        raise ValueError('first-fill reference does not match this fixture and profile')
    baseline = reference['lengths']
    shorter = [(file, baseline[file], size) for file, size in roster.items() if size < baseline[file]]
    assert not shorter, ('first fill regressed', len(shorter), shorter[:12])
    print('first-fill reference matched:', len(roster), 'files;',
          sum(baseline.values()), 'reference bytes;', sum(roster.values()), 'actual bytes', flush=True)


def test(cli, scratch, profile, passes, loop_member, first_write, truncate_donor, mixed,
         first_fill_reference, named_after_fill, no_release):
    case = Path(tempfile.mkdtemp(prefix=f'full-copy-{profile}-', dir=scratch))
    print('fixture:', case, flush=True)
    mount = case / 'mnt'
    mount.mkdir()
    image = case / 'member.img'
    member = image
    loop = None
    sources = []
    pool = 'copy' + secrets.token_hex(5)
    env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
    owner = None

    def ctl(*args):
        return sp.run([cli, *args], env=env, check=True, timeout=60)

    named = NamedVolume(cli, ctl, case, env, pool) if mixed or named_after_fill else None
    short_refills = []
    refill_intervals = []

    def mounted():
        # stat can fail after killing the FUSE owner. Mountinfo escapes spaces.
        def unescape(field):
            return re.sub(r'\\([0-7]{3})', lambda m: chr(int(m[1], 8)), field)
        return any(unescape(line.split()[4]) == str(mount)
                   for line in Path('/proc/self/mountinfo').read_text().splitlines())

    def start(phase, flags=()):
        nonlocal owner
        with (case / f'{phase}.log').open('xb') as out:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
                              mount, '--coherency', profile,
                              *flags, '--devices', member], env=env, stdin=sp.DEVNULL,
                             stdout=out, stderr=sp.STDOUT)
        deadline = time.monotonic() + 30
        while owner.poll() is None and time.monotonic() < deadline:
            if mounted():
                fs, options = sp.check_output(['findmnt', '-rn', '-M', mount, '-o',
                                              'FSTYPE,OPTIONS'], timeout=5, text=True).split()
                assert fs == 'fuse' and ('ro' if flags else 'rw') in options.split(',')
                assert mount.stat().st_ino == 1
                status = sp.run([cli, 'pool', 'status', pool], env=env, timeout=5,
                                stdout=sp.DEVNULL, stderr=sp.DEVNULL)
                if status.returncode == 0:
                    return
            time.sleep(0.05)
        raise AssertionError(('mount did not become ready', phase, owner.poll()))

    root = mount / 'subdir'
    dest = root / 'filler'
    guard = root / 'nested' / 'retained'
    guard_bytes = b'first acknowledged ACL image'
    probe = root / 'without-release'

    def guard_image():
        return tuple(metadata(p) for p in (root, guard.parent, guard)), guard.read_bytes()

    def copy_tree(source, number):
        began = time.monotonic_ns()
        result = sp.run(['cp', '-rf', source, root], env=env,
                        capture_output=True, timeout=220)
        if named is not None and number > 1:
            refill_intervals.append((began, time.monotonic_ns()))
        (case / f'{number:03}-{source.parent.name}.stderr').write_bytes(result.stderr)
        errors = result.stderr.splitlines()
        assert result.returncode == 1 and errors, (result.returncode, result.stderr)
        assert all(line.endswith(b': No space left on device') for line in errors), errors
        copied = {p.name: (p.stat().st_size, metadata(p)) for p in dest.iterdir()}
        assert copied.keys() == set(os.listdir(source)), 'missing output from copy'
        print('pass:', number, source.parent.name, 'bytes:', sum(size for size, _ in copied.values()),
              'full files:', sum(size == FILE_BYTES for size, _ in copied.values()), flush=True)
        return copied

    def verify_image(expected, phase_for):
        assert {path.name for path in dest.iterdir()} == expected.keys()
        for name, (size, attrs) in expected.items():
            path = dest / name
            data = path.read_bytes()
            assert len(data) == size, ('wrong length', name, size, len(data))
            assert data == contents(phase_for(name), name)[:size], ('wrong bytes', name)
            assert metadata(path) == attrs, ('wrong metadata', name)

    def snapshot(name):
        helper = Path(__file__).with_name('pinned') / 'snapshot-tree.py'
        roster = case / f'{name}.tree'
        with roster.open('xb') as out:
            sp.run([sys.executable, '-I', helper, root], check=True, stdout=out, timeout=60)
        return roster.read_bytes()

    def no_release_control():
        initial = hashlib.shake_256(b'no-release:initial').digest(BLOCK_BYTES)
        accepted = len(initial)
        limit = FILE_BYTES
        growth = hashlib.shake_256(b'no-release:append').digest(limit)
        with mmap.mmap(-1, BLOCK_BYTES) as aligned:
            fd = os.open(probe, os.O_WRONLY | os.O_DIRECT)
            try:
                for offset in range(0, limit, BLOCK_BYTES):
                    before = os.fstat(fd)
                    attrs = metadata(probe)
                    aligned[:] = growth[offset:offset + BLOCK_BYTES]
                    try:
                        written = os.pwrite(fd, aligned, accepted)
                    except OSError as error:
                        if error.errno != errno.ENOSPC:
                            raise
                        os.fsync(fd)
                        after = os.fstat(fd)
                        assert (after.st_size, after.st_nlink, after.st_mtime_ns, after.st_ctime_ns) == (
                            before.st_size, before.st_nlink, before.st_mtime_ns, before.st_ctime_ns)
                        assert metadata(probe) == attrs, 'first refusal changed probe metadata'
                        break
                    assert written == BLOCK_BYTES, (accepted, written)
                    accepted += written
                    os.fsync(fd)
                else:
                    raise AssertionError('no exhaustion within 4 MiB of same-file growth')

                space = os.statvfs(root)
                assert space.f_bavail == 0, ('Pool still reports ordinary credit', space.f_bavail)
                assert probe.read_bytes() == initial + growth[:accepted - len(initial)]
                retained = snapshot('before-repeated-refusal')
                for attempt in (1, 2):
                    aligned[:] = hashlib.shake_256(f'no-release:retry:{attempt}'.encode()).digest(BLOCK_BYTES)
                    try:
                        written = os.pwrite(fd, aligned, accepted)
                    except OSError as error:
                        if error.errno != errno.ENOSPC:
                            raise
                    else:
                        raise AssertionError(('append did not refuse', attempt, accepted, written))
                    os.fsync(fd)
                    assert snapshot(f'after-refusal-{attempt}') == retained, ('refusal changed tree', attempt)
            finally:
                os.close(fd)
        print('NO-RELEASE-REFUSAL:', 'offset', accepted, 'offered', BLOCK_BYTES,
              'errno', errno.ENOSPC, 'statvfs_available', 0, flush=True)
        return retained

    def first_replacement(first):
        name = min(name for name, (size, _) in first.items() if size == FILE_BYTES)
        path = dest / name
        payload = contents('second', name)[:FIRST_WRITE_BYTES]
        # Bypass the Linux writeback cache in both FUSE profiles. A successful
        # pwrite must acknowledge the real write, not just dirty kernel pages.
        with mmap.mmap(-1, FIRST_WRITE_BYTES) as aligned:
            aligned[:] = payload
            fd = os.open(path, os.O_WRONLY | os.O_DIRECT)
            try:
                os.ftruncate(fd, 0)
                try:
                    written = os.pwrite(fd, aligned, 0)
                except OSError as error:
                    if error.errno != errno.ENOSPC:
                        raise
                    assert os.fstat(fd).st_size == 0, ('refusal changed EOF', name)
                    raise AssertionError(('first write after successful truncate returned ENOSPC',
                                          name, FIRST_WRITE_BYTES)) from error
                assert written == FIRST_WRITE_BYTES, ('short first write', name, written)
                os.fsync(fd)
            finally:
                os.close(fd)
        print('first replacement bytes:', written, name, flush=True)
        return name

    try:
        for phase in (('first',) if named_after_fill or no_release else ('first', 'second')):
            source = case / phase / 'filler'
            sources.append(source)
            source.mkdir(parents=True)
            for n in range(FILE_COUNT):
                name = f'blob-{n:03}'
                (source / name).write_bytes(contents(phase, name))
        source_order = os.listdir(sources[0])
        if len(sources) == 2:
            assert source_order == os.listdir(sources[1]), 'copy source order differs'
        with image.open('xb') as f:
            f.truncate(256 << 20)
        if loop_member:
            loop = sp.check_output(['losetup', '--find', '--show', image],
                                   text=True, timeout=15).strip()
            member = Path(loop)
            sp.run(['udevadm', 'settle'], check=True, timeout=30)
            ctl('pool', 'create', pool, '--no-mount', '--zero', '--devices', member)
        else:
            ctl('pool', 'create', pool, '--file-devices', '--no-mount', '--devices', member)
        if named is not None:
            named.seed(member)
        start('live')
        root.mkdir(mode=0o750)
        sp.run(['setfacl', '-dm', 'u:65534:rwx,g::rwx,o::r-x,m::rwx', root],
               env=env, check=True, timeout=10)
        guard.parent.mkdir(mode=0o771)
        guard.write_bytes(guard_bytes)
        os.setxattr(guard, 'user.copy_guard', b'unchanged!')
        sync(guard)
        saved_guard = guard_image()
        assert 'system.posix_acl_default' in os.listxattr(root)
        assert 'system.posix_acl_access' in os.listxattr(guard)
        if no_release:
            with mmap.mmap(-1, BLOCK_BYTES) as aligned:
                aligned[:] = hashlib.shake_256(b'no-release:initial').digest(BLOCK_BYTES)
                fd = os.open(probe, os.O_CREAT | os.O_EXCL | os.O_WRONLY | os.O_DIRECT, 0o640)
                try:
                    assert os.pwrite(fd, aligned, 0) == BLOCK_BYTES
                    os.fsync(fd)
                finally:
                    os.close(fd)
        first = copy_tree(sources[0], 1)
        assert any(size == FILE_BYTES for size, _ in first.values())
        first_fill = {
            'version': FIRST_FILL_SCHEMA,
            'profile': profile,
            'carrier': 'loop' if loop_member else 'file',
            'mixed': mixed,
            'source_order': source_order,
            'lengths': {file: first[file][0] for file in source_order},
        }
        if no_release:
            first_fill['no_release'] = True
        (case / 'first-fill.json').write_text(json.dumps(first_fill) + '\n', encoding='utf-8')
        if first_fill_reference is not None:
            check_first_fill(first_fill_reference, first_fill)
        if named is not None:
            previous_seq = named.attach('live', owner_log=case / 'live.log')
            named.verify()
            if mixed:
                named.start_overwrites()
        if no_release:
            source, current = sources[0], first
            # Settle the ordinary fill before establishing the refusal oracle.
            for path in dest.iterdir():
                sync(path)
            for path in (dest, guard.parent, root, mount):
                sync(path)
            retained = no_release_control()
        elif named_after_fill:
            source, current = sources[0], first
        elif first_write:
            current = first.copy()
            if truncate_donor:
                # Choose a different full file, retain its inode and check
                # its empty image across both imports with the replacement.
                donor = sorted(name for name, (size, _) in first.items() if size == FILE_BYTES)[1]
                os.truncate(dest / donor, 0)
                current[donor] = 0, first[donor][1]
                print('additional truncate:', donor, flush=True)
            replaced = first_replacement(first)
            current[replaced] = FIRST_WRITE_BYTES, first[replaced][1]
        else:
            # No sync, sleep, remount or maintenance request between copies.
            for number in range(2, passes + 1):
                source = sources[(number - 1) % 2]
                current = copy_tree(source, number)
                for file, (_, attrs) in first.items():
                    assert current[file][1] == attrs, ('replacement changed metadata', number, file)
                assert guard_image() == saved_guard
                short = [(file, size, current[file][0]) for file, (size, _) in first.items()
                         if current[file][0] < size]
                if mixed:
                    print('short refill files:', number, len(short), short[:12], flush=True)
                    if short:
                        short_refills.append(number)
                else:
                    assert not short, ('false exhaustion after successful truncate', number,
                                       len(short), short[:12])

        if mixed:
            named.stop_overwrites()
            flushes = [sum(a < end and b > start for a, b in named.acks)
                       for start, end in refill_intervals]
            print('overlapping named flushes:', flushes, flush=True)
            # Refusal before pwrite accepted bytes leaves an exact oracle.
            # A failed barrier after an accepted write is not such a cut.
            if named.failure is not None:
                stage, error = named.failure
                assert stage == 'pwrite' and isinstance(error, OSError) and error.errno == errno.ENOSPC, named.failure
            named.verify()

        def phase_for(name):
            if first_write:
                return 'second' if name == replaced else 'first'
            return source.parent.name

        verify_image(current, phase_for)
        for path in dest.iterdir():
            sync(path)
        for path in (dest, guard.parent, root, mount):
            sync(path)
        verify_image(current, phase_for)
        assert guard_image() == saved_guard
        if named_after_fill:
            # No file operation can replenish a named turn during this phase.
            # A failed sync has no exact successor oracle; only pwrite ENOSPC
            # may continue to the cold check with the last acknowledged image.
            named.overwrite(count=NAMED_POST_FILL_WRITES)
            if named.failure is not None:
                stage, error = named.failure
                assert stage == 'pwrite' and isinstance(error, OSError) and error.errno == errno.ENOSPC, named.failure
            print('post-fill named flushes:', len(named.acks), flush=True)
            named.verify()
        owner.kill()
        assert owner.wait(timeout=12) == -signal.SIGKILL
        owner = None
        if named is not None:
            named.close(killed=True)
            sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)
        else:
            sp.run(['fusermount3', '-u', mount], check=True, timeout=10)
        start('cold-writable')
        if no_release:
            assert snapshot('cold-writable') == retained
        verify_image(current, phase_for)
        assert guard_image() == saved_guard

        new_guard_image = saved_guard
        if named is not None:
            assert named.attach('cold-writable', owner_log=case / 'cold-writable.log') > previous_seq
            named.verify()
            named.close(shared=True)
        elif not no_release:
            # Replace an existing same-size xattr. Do not require the full Pool to
            # allocate a new file to prove the recovered writer is usable.
            new_guard_value = b'after-cold'
            assert len(new_guard_value) == len(os.getxattr(guard, 'user.copy_guard'))
            os.setxattr(guard, 'user.copy_guard', new_guard_value, os.XATTR_REPLACE)
            sync(guard)
            assert os.getxattr(guard, 'user.copy_guard') == new_guard_value
            (saved_root, saved_parent, (*guard_stat, guard_xattrs)), guard_data = saved_guard
            expected_attrs = dict(guard_xattrs)
            expected_attrs['user.copy_guard'] = new_guard_value
            new_guard_image = ((saved_root, saved_parent, (*guard_stat, expected_attrs)), guard_data)
            assert guard_image() == new_guard_image
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=12) == 0 and not mounted()
        owner = None
        if named is not None:
            with image.open('rb') as raw:
                before = hashlib.file_digest(raw, 'sha256').digest()
        start('cold-read-only', ['--read-only'])
        if no_release:
            assert snapshot('cold-read-only') == retained
        verify_image(current, phase_for)
        assert guard_image() == new_guard_image
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=12) == 0 and not mounted()
        owner = None
        if named is not None:
            with image.open('rb') as raw:
                assert hashlib.file_digest(raw, 'sha256').digest() == before, 'read-only import changed member'
            if named_after_fill:
                print('NAMED-POST-FILL-COLD-EXACT', profile, flush=True)
                assert len(named.acks) == NAMED_POST_FILL_WRITES and named.failure is None, (
                    'post-fill named admission failed after exact recovery',
                    len(named.acks), named.failure)
            else:
                print('FUSE-BLOCK-COLD-EXACT', profile, passes, flush=True)
                first_bytes = sum(size for size, _ in first.values())
                assert (first_bytes >= MIXED_FIRST_FLOOR and not short_refills
                        and named.failure is None and all(flushes)), (
                    'mixed refill gate failed after exact recovery',
                    {'first_bytes': first_bytes, 'required_first_bytes': MIXED_FIRST_FLOOR,
                     'short_refills': short_refills, 'named_failure': named.failure,
                     'named_flushes_per_refill': flushes})
    finally:
        if named is not None:
            named.stopped.set()
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=12)
        if named is not None:
            if named.process is not None:
                if named.process.poll() is None:
                    named.process.terminate()
                    try:
                        named.process.wait(timeout=12)
                    except sp.TimeoutExpired:
                        named.process.kill()
                        named.process.wait(timeout=12)
                named.wait_gone()
            named.stop_overwrites()
        if mounted():
            unmount = ['umount', '--lazy', '--no-canonicalize'] if mixed else ['fusermount3', '-u']
            sp.run([*unmount, mount], check=True, timeout=10)
        assert not mounted()
        if loop is not None:
            sp.run(['losetup', '--detach', loop], check=True, timeout=15)
            sp.run(['udevadm', 'settle'], check=True, timeout=30)
            assert not sp.check_output(['losetup', '--associated', image], timeout=10).strip()
        image.unlink(missing_ok=True)
        for source in sources:
            if source.is_dir():
                for path in source.iterdir():
                    path.unlink()
    carrier = 'loop' if loop_member else 'file'
    if first_write:
        print('FUSE-FIRST-TRUNCATE-WRITE-RECOVERY-PASS', profile, carrier, flush=True)
    elif no_release:
        print('FUSE-NO-RELEASE-REFUSAL-RECOVERY-PASS', profile, carrier, flush=True)
    elif named_after_fill:
        print('NAMED-POST-FILL-RECOVERY-PASS', profile, carrier, flush=True)
    elif mixed:
        print('FUSE-BLOCK-REFILL-RECOVERY-PASS', profile, passes, carrier, flush=True)
    else:
        print('FUSE-FULL-COPY-REUSE-RECOVERY-PASS', profile, passes, carrier, flush=True)


if __name__ == '__main__':
    if not __debug__:
        sys.exit('run with asserts enabled (without -O)')
    parser = argparse.ArgumentParser(description='Check full mounted copy and cold recovery')
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('profile', choices=('strict', 'writeback'))
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--passes', type=int, default=2)
    mode.add_argument('--named-after-fill', action='store_true',
                      help='check 192 durable named overwrites after one full, synced FUSE copy')
    mode.add_argument('--no-release', action='store_true',
                      help='refuse repeated direct growth after fill with no file truncated or removed')
    mode.add_argument('--first-write', action='store_true',
                      help='check the first write after a single truncate instead of a second copy')
    parser.add_argument('--loop-member', action='store_true')
    parser.add_argument('--first-fill-reference', type=Path,
                        help='require at least each file length from an earlier first-fill.json')
    parser.add_argument('--mixed', action='store_true',
                        help='run six uncapped copies with concurrent named ublk writes')
    parser.add_argument('--truncate-donor', action='store_true',
                        help='truncate a second full file before the first-write check')
    args = parser.parse_args()
    if args.truncate_donor and not args.first_write:
        parser.error('--truncate-donor requires --first-write')
    if args.no_release and (not args.loop_member or args.mixed):
        parser.error('--no-release requires --loop-member without --mixed')
    if args.named_after_fill and (not args.loop_member or args.mixed):
        parser.error('--named-after-fill requires --loop-member without --mixed')
    if args.mixed and (not args.loop_member or args.first_write or args.passes != 6):
        parser.error('--mixed requires --loop-member --passes 6')
    if args.passes < 2:
        parser.error('--passes must be at least 2')
    cli = args.cli.resolve(strict=True)
    scratch = args.scratch.resolve(strict=True)
    if not cli.is_file() or not os.access(cli, os.X_OK) or not scratch.is_dir():
        parser.error('expected an executable tidefsctl and an existing private scratch directory')
    reference = None
    if args.first_fill_reference is not None:
        try:
            reference = json.loads(args.first_fill_reference.read_text(encoding='utf-8'))
        except (OSError, ValueError) as error:
            parser.error(f'cannot read first-fill reference: {error}')
        if not isinstance(reference, dict):
            parser.error('expected a first-fill reference object')
    test(cli, scratch, args.profile, args.passes, args.loop_member, args.first_write,
         args.truncate_donor, args.mixed, reference, args.named_after_fill, args.no_release)
