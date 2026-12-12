#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise rename and timestamp replies after a Linux FUSE owner is fenced."""

import argparse
import errno
from pathlib import Path
import os
import re
import shutil
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
parser.add_argument('scratch', type=Path, help='existing private scratch directory on the QA host')
parser.add_argument('--coherency', choices=('strict', 'writeback'), default='writeback')
parser.add_argument('--timestamp-reference', action='store_true',
                    help='require the old false success for explicit timestamps after fencing')
parser.add_argument('--sparse-fixtures', action='store_true',
                    help='do not preallocate loop images on private tmpfs')
parser.add_argument('--unfenced-reference', action='store_true', help='require the old behavior instead')
parser.add_argument('--replacement', action='store_true',
                    help='verify replacement with a last open link or a surviving hard link')
args = parser.parse_args()
assert not (args.timestamp_reference and args.unfenced_reference)
if args.replacement and (args.timestamp_reference or args.unfenced_reference):
    parser.error('--replacement requires current fencing behavior')
ctl = args.binary.resolve(strict=True)
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')

# LTO can inline the commit and scoped sync. Identify the final call by its
# target and position in the acknowledgement helper, not by an absent frame.
def probe_ranges(ctl):
    def binutils(tool, *flags):
        return sp.check_output([tool, *flags, ctl], env=dict(os.environ, LC_ALL='C'),
                               text=True, timeout=15)

    symbols = [row for line in binutils('nm', '-S', '-n').splitlines()
               if len(row := line.split()) == 4 and row[2] in ('T', 't')]

    def symbol(pattern):
        (row,) = [row for row in symbols if pattern in row[3]]
        return row

    rename = symbol('VfsLocalFileSystem$u20$as$u20$tidefs_vfs_engine..VfsEngine$GT$6rename17h')
    pool = symbol('4pool4Pool16sync_all_members17h')
    barrier = symbol('PoolRuntime25finish_local_carrier_sync17h')
    ack = symbol('PoolDatasetOwner37commit_mounted_rename_acknowledgement17h')
    listing = binutils('objdump', '-d', '--no-show-raw-insn', f'--disassemble={ack[3]}')
    assert 'file format elf64-x86-64' in listing, 'rename fault probe requires x86-64 ELF'
    insns = [(int(pc, 16), op, arg) for pc, op, arg in re.findall(
        r'^\s*([0-9a-f]+):[ \t]+(\S+)[ \t]+([^\n]*)$', listing, re.M)]

    # A default PIE may call through the GOT. Accept only the loader's exact
    # relative relocation to a known function entry.
    relocations = {int(offset, 16): int(target, 16) for offset, target in re.findall(
        r'^([0-9a-f]+)\s+[0-9a-f]+\s+R_X86_64_RELATIVE[ \t]+([0-9a-f]+)[ \t]*$',
        binutils('readelf', '-rW'), re.M)}

    def called_entry(arg):
        direct = re.match(r'^([0-9a-f]+)\s+<', arg)
        if direct:
            return int(direct[1], 16)
        got = re.match(r'^\*[^\s]+\(%rip\)\s+#\s+([0-9a-f]+)\s+<', arg)
        if got:
            return relocations.get(int(got[1], 16))
        return None

    calls = [(pc, insns[i+1][0], called_entry(arg))
             for i, (pc, op, arg) in enumerate(insns[:-1]) if op == 'call']
    commit_entries = {int(row[0], 16) for row in symbols
                      if 'PoolDatasetOwner12force_commit17h' in row[3]
                      or 'PoolDatasetOwner19commit_with_cleanup17h' in row[3]}
    (commit,) = [pc for pc, _, entry in calls if entry in commit_entries]
    (sync, returned_at), = [(pc, ret) for pc, ret, entry in calls if entry == int(barrier[0], 16)]
    assert int(ack[0], 16) <= commit < sync < returned_at < int(ack[0], 16) + int(ack[1], 16)
    print(f'final sync call {sync:x}; return PC {returned_at:x}', flush=True)
    return [':'.join(row[:2]) for row in (rename, pool)] + [f'{returned_at:x}:1']


ranges = probe_ranges(ctl)

work = Path(tempfile.mkdtemp(prefix='tidefs-rename-sync.', dir=args.scratch.resolve(strict=True)))
print('fixture:', work, flush=True)
so = work / 'final-sync.so'
sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
        '-o', so, Path(__file__).with_name('final-sync.c'), '-ldl'], check=True, timeout=30)


class Mirror:
    def __init__(self, path):
        self.path = path
        self.mountpoint = path / 'mount'
        self.name = 'rename' + path.parent.name.rsplit('.', 1)[-1] + path.name
        self.dev = 'tidefs-' + self.name
        self.env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='45' * 32)
        self.owner = None
        self.members = []
        path.mkdir()
        self.mountpoint.mkdir()

    def cli(self, *args):
        return sp.check_output([ctl, *args], env=self.env, text=True, timeout=60)

    def create(self):
        for i in range(2):
            image = self.path / f'member{i}.img'
            with image.open('xb') as f:
                if args.sparse_fixtures:
                    f.truncate(1 << 30)
                else:
                    os.posix_fallocate(f.fileno(), 0, 1 << 30)
            loop = sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=20).strip()
            self.members.append((image, loop))
        sp.run(['udevadm', 'settle', '--timeout=10'], check=True, timeout=15)
        self.cli('pool', 'create', '--no-mount', self.name, '--devices',
                 *(loop for _, loop in self.members), '--redundancy', 'replicated=2')

    def mount_source(self):
        return sp.run(['findmnt', '-C', '-rn', '-M', self.mountpoint, '-o', 'SOURCE,FSTYPE'],
                      text=True, capture_output=True, timeout=5).stdout.strip()

    def mount(self, stage, preload=None, readonly=False):
        assert self.owner is None and not self.mount_source()
        cmd = [ctl, 'pool', 'import', self.name, '--foreground', '--exit-on-unmount',
               '--mountpoint', self.mountpoint, '--devices',
               *(loop for _, loop in self.members), '--fs-name', self.dev, '--coherency', args.coherency,
               '--options', 'noatime,dev,allow_other']
        if args.coherency == 'writeback':
            cmd.append('--writeback-cache')
        if readonly:
            cmd.append('--read-only')
        log = self.path / f'{stage}.log'
        with log.open('xb') as f:
            self.owner = sp.Popen(cmd, env=self.env | (preload or {}), stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and self.owner.poll() is None:
            if self.mount_source() == f'{self.dev} fuse':
                ready = sp.run([ctl, 'pool', 'status', self.name], env=self.env, timeout=5,
                               stdout=sp.DEVNULL, stderr=sp.DEVNULL)
                if ready.returncode == 0:
                    return
            time.sleep(.025)
        raise AssertionError(log.read_text())

    def unmount(self):
        source = self.mount_source()
        if source:
            assert source == f'{self.dev} fuse', source
            sp.run(['umount', '--', self.mountpoint], check=True, timeout=20)
        assert not self.mount_source()

    def cut(self):
        assert self.owner.poll() is None
        self.owner.kill()
        assert self.owner.wait(timeout=12) == -9
        self.owner = None

    def close(self):
        self.cli('pool', 'export', self.name, '--devices', *(loop for _, loop in self.members))
        assert self.owner.wait(timeout=15) == 0 and not self.mount_source()
        self.owner = None

    def cleanup(self):
        if self.owner is not None and self.owner.poll() is None:
            self.owner.kill()
            self.owner.wait(timeout=12)
        self.unmount()
        for image, loop in self.members:
            mapped = sp.check_output(['losetup', '-j', image], text=True, timeout=5)
            assert mapped.startswith(loop + ':'), mapped
            sp.run(['losetup', '-d', loop], check=True, timeout=15)
            assert not sp.check_output(['losetup', '-j', image], text=True, timeout=5)
            image.unlink()


def require_eio(op, *args, **kwargs):
    try:
        op(*args, **kwargs)
    except OSError as err:
        assert err.errno == errno.EIO, err
        return
    raise AssertionError(f'{op.__name__} incorrectly acknowledged')


def times(st):
    return st.st_atime_ns, st.st_mtime_ns


seed_times = (1_500_000_000_123_456_789, 1_500_100_000_987_654_321)
path_times = (1_600_000_000_123_456_789, 1_600_100_000_987_654_321)
fd_times = (1_700_000_000_123_456_789, 1_700_100_000_987_654_321)


def start(case, fault):
    case.create()
    marker = case.path / 'injected'
    marker.touch(exist_ok=False)
    preload = {'LD_PRELOAD': str(so), 'TIDEFS_TEST_MEMBER': case.members[0][1],
               'TIDEFS_TEST_MARKER': str(marker), 'TIDEFS_TEST_SYMBOLS': ','.join(ranges)} if fault else None
    case.mount('original', preload)
    return marker


def run(case, fault):
    marker = start(case, fault)
    m = case.mountpoint
    left, right = b'first durable payload\n', b'second durable payload\n'
    for name, body in [('left', left), ('right', right)]:
        with (m / name).open('xb') as f:
            f.write(body)
            f.flush()
            os.fsync(f.fileno())
    inodes = [(m / name).stat().st_ino for name in ('left', 'right')]
    target = m / 'right'
    expected_times = seed_times
    fd = os.open(target, os.O_RDONLY)
    try:
        dirfd = os.open(m, os.O_RDONLY | os.O_DIRECTORY)
    except BaseException:
        os.close(fd)
        raise
    try:
        os.utime(target, ns=seed_times)
        assert times(os.fstat(fd)) == seed_times
        os.fsync(fd)
        os.fsync(dirfd)
        if fault:
            require_eio(os.rename, m / 'left', m / 'committed')
            assert marker.read_text() == 'INJECTED-RENAME-FINAL-MEMBER-EIO\n'
            if args.unfenced_reference:
                os.fsync(dirfd)
                os.rename(m / 'right', m / 'advanced')
            else:
                require_eio(os.fsync, dirfd)
                require_eio(os.rename, m / 'right', m / 'advanced')
                for name, subject, requested in [('path', target, path_times), ('fd', fd, fd_times)]:
                    if args.timestamp_reference:
                        os.utime(subject, ns=requested)
                    else:
                        require_eio(os.utime, subject, ns=requested)
                    observed = times(os.fstat(fd))
                    if not args.timestamp_reference:
                        assert observed == seed_times, (requested, seed_times, observed)
                    print(args.coherency, name, 'timestamp returned',
                          'success' if args.timestamp_reference else 'EIO',
                          'observed', observed, flush=True)
        else:
            os.utime(target, ns=path_times)
            assert times(os.fstat(fd)) == path_times
            os.utime(fd, ns=fd_times)
            assert times(target.stat()) == fd_times
            expected_times = fd_times
            os.fsync(fd)
            os.rename(m / 'left', m / 'committed')
        case.cut()  # No later close can make the rename or attributes durable.
    finally:
        for opened in (fd, dirfd):
            try:
                os.close(opened)
            except OSError as err:
                if case.owner is not None or err.errno not in (errno.ENOTCONN, errno.EIO):
                    raise
    case.unmount()
    case.mount('reopened', readonly=True)
    second = 'advanced' if fault and args.unfenced_reference else 'right'
    assert sorted(p.name for p in m.iterdir()) == sorted(('committed', second))
    for name, body, ino in [('committed', left, inodes[0]), (second, right, inodes[1])]:
        assert (m / name).stat().st_ino == ino
        assert (m / name).read_bytes() == body
    assert times((m / second).stat()) == expected_times
    print(args.coherency, "cold timestamps", expected_times, flush=True)
    case.close()
    print(('unfenced control' if args.unfenced_reference else 'fenced') if fault else 'acknowledged',
          'rename and exact cold readback: PASS', flush=True)


def run_replacement(case, fault, surviving_link):
    marker = start(case, fault)
    m = case.mountpoint
    moved, displaced, guard = b'moved file\n', b'displaced file\n', b'unrelated file\n'
    for name, body in [('source', moved), ('destination', displaced), ('guard', guard)]:
        with (m / name).open('xb') as f:
            f.write(body)
            f.flush()
            os.fsync(f.fileno())
    if surviving_link:
        os.link(m / 'destination', m / 'alias')
    moved_stat = (m / 'source').stat()
    guard_stat = (m / 'guard').stat()
    fd = os.open(m / 'destination', os.O_RDONLY | os.O_CLOEXEC)
    try:
        displaced_stat = os.fstat(fd)
        assert len({moved_stat.st_ino, displaced_stat.st_ino, guard_stat.st_ino}) == 3
        assert displaced_stat.st_nlink == 1 + surviving_link
        dirfd = os.open(m, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(dirfd)
            if fault:
                require_eio(os.replace, m / 'source', m / 'destination')
                assert marker.read_text() == 'INJECTED-RENAME-FINAL-MEMBER-EIO\n'
                require_eio(os.fsync, dirfd)
                require_eio(os.rename, m / 'guard', m / 'changed')
            else:
                os.replace(m / 'source', m / 'destination')
                pinned = os.fstat(fd)
                assert pinned.st_ino == displaced_stat.st_ino
                assert pinned.st_nlink == int(surviving_link)
                assert os.pread(fd, len(displaced) + 1, 0) == displaced
                assert (m / 'destination').stat().st_ino == moved_stat.st_ino
                assert (m / 'destination').read_bytes() == moved
            case.cut()  # No later writer, flush or export may settle the rename.
        finally:
            os.close(dirfd)
    finally:
        try:
            os.close(fd)
        except OSError as err:
            if case.owner is not None or err.errno not in (errno.ENOTCONN, errno.EIO):
                raise
    case.unmount()
    case.mount('reopened', readonly=True)
    expected = {'destination': (moved_stat.st_ino, moved), 'guard': (guard_stat.st_ino, guard)}
    if surviving_link:
        expected['alias'] = (displaced_stat.st_ino, displaced)
    assert {path.name for path in m.iterdir()} == set(expected)
    for name, (inode, body) in expected.items():
        path = m / name
        st = path.stat()
        assert (st.st_ino, st.st_nlink) == (inode, 1)
        assert path.read_bytes() == body
    case.close()
    print(args.coherency, 'surviving link' if surviving_link else 'last open link',
          'final barrier EIO' if fault else 'acknowledged', 'exact cold replacement: PASS', flush=True)


try:
    for label, fault in [('fault', True), ('success', False)]:
        cases = [('open', False), ('linked', True)] if args.replacement else [('', False)]
        for suffix, linked in cases:
            case = Mirror(work / (label + suffix))
            try:
                if args.replacement:
                    run_replacement(case, fault, linked)
                else:
                    run(case, fault)
            except BaseException:
                for log in sorted(case.path.glob('*.log')):
                    print(log.name, log.read_text()[-4096:], flush=True)
                raise
            finally:
                case.cleanup()
except BaseException:
    print('fixture retained for inspection:', work, flush=True)
    raise
else:
    shutil.rmtree(work)
print('MOUNTED-RENAME-REPLACEMENT-PASS' if args.replacement else 'MOUNTED-RENAME-FINAL-SYNC-PASS')
