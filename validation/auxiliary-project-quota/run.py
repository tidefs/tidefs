# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Direct I/O to two canonical block carriers sharing one quota-backed tier."""
import contextlib
import json
import mmap
import os
from pathlib import Path
import re
import signal
import subprocess as sp
import sys
import time

CLI, ROOT, DEVICE = sys.argv[1:]
ROOT = Path(ROOT)
BLOCK = 4096


def until(fn, detail):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        value = fn()
        if value:
            return value
        time.sleep(0.02)
    raise AssertionError(detail())


def quota(project):
    raw = sp.check_output([ROOT / 'quota', DEVICE, str(project)], text=True, timeout=10)
    kib, used = map(int, raw.split())
    assert used <= 1024 * kib, (project, used, kib)
    return used


class Volume:
    def __init__(self, dataset, ident, project):
        self.project = project
        self.image = ROOT / f'member-{dataset}'
        self.directory = ROOT / 'tier' / dataset
        self.pool = ident * 16
        self.target = self.pool + '/' + '04' * 16
        self.common = ['--canonical-member', '08' * 16, '--devices', self.image]
        self.offline('pool', 'create', self.pool, '--file-devices', '--member-bytes', '16777216')
        self.floor = self.offline('volume', 'create', self.target, '--size', '16384')['generation']

    def offline(self, *args):
        return json.loads(sp.check_output([CLI, *args, '--json', *self.common], timeout=30))

    @contextlib.contextmanager
    def attached(self, tag, follow=False, readonly=False):
        log = ROOT / f'{self.directory.name}-{tag}.log'
        args = ['setpriv', '--bounding-set=-sys_resource', CLI, 'block', 'attach', self.target,
                '--minimum-generation', str(self.floor), '--queue-depth', '8', *self.common]
        if follow:
            args += ['--pack-copy-dir', self.directory, '--pack-bytes', '12288', '--pack-follow']
        if readonly:
            args += ['--read-only']
        with log.open('xb') as fd:
            child = sp.Popen(args, stdout=fd, stderr=sp.STDOUT, stdin=sp.DEVNULL)
        try:
            def serving():
                assert child.poll() is None, log.read_text()
                return re.search(r'^tidefs ublk carrier: serving (/dev/ublkb\d+)$', log.read_text(), re.M)
            path = until(serving, log.read_text)[1]
            status = dict(line.split(':', 1) for line in Path(f'/proc/{child.pid}/status').read_text().splitlines())
            assert all(not int(status[key], 16) & (1 << 24) for key in ('CapEff', 'CapBnd'))
            flags = os.O_DIRECT | os.O_CLOEXEC | (os.O_RDONLY if readonly else os.O_RDWR)
            direct = until(lambda: os.open(path, flags) if Path(path).exists() else None, log.read_text)
            try:
                yield direct, log
            finally:
                os.close(direct)
            child.send_signal(signal.SIGTERM)
            assert child.wait(timeout=20) == 0, log.read_text()
            until(lambda: not Path('/sys/class/block', Path(path).name).exists(), log.read_text)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=10)

    def packs(self):
        return set(self.directory.glob('*.tpack'))


def write(disk, value):
    with mmap.mmap(-1, BLOCK) as page:
        page[:] = bytes([value]) * BLOCK
        assert os.pwritev(disk, [page], 0) == BLOCK
    os.fsync(disk)


def exact(disk, value):
    with mmap.mmap(-1, BLOCK) as page:
        assert os.preadv(disk, [page], 0) == BLOCK
        assert page[:] == bytes([value]) * BLOCK


def installed(volume, disk, value, old=None):
    # A name alone precedes verified readback. The worker's own verification
    # can open the file once; observe repeated opens through direct reads.
    import ctypes
    api = ctypes.CDLL(None, use_errno=True)
    p = until(lambda: next(iter(volume.packs() - ({old} if old else set())), None),
              lambda: f'no new pack for {volume.directory}')
    watch = api.inotify_init1(os.O_CLOEXEC | os.O_NONBLOCK)
    assert watch >= 0
    try:
        assert api.inotify_add_watch(watch, os.fsencode(p), 0x20 | 0x10) >= 0
        seen = 0
        def reads_pack():
            nonlocal seen
            exact(disk, value)
            try:
                events = os.read(watch, 4096)
            except BlockingIOError:
                return False
            assert len(events) % 16 == 0
            seen += sum(int.from_bytes(events[i+4:i+8], sys.byteorder) == 0x20
                        for i in range(0, len(events), 16))
            return seen >= 2
        until(reads_pack, lambda: f'not reading from {p}')
    finally:
        os.close(watch)
    return p


left, right = Volume('a', '07', 21), Volume('b', '09', 22)
for v, value in ((left, 0x21), (right, 0x32)):
    with v.attached('seed') as (disk, _):
        write(disk, value)
        exact(disk, value)

assert (quota(21), quota(22)) == (4096, 4096)
with left.attached('follow', follow=True) as (a, alog), right.attached('follow', follow=True) as (b, blog):
    old_a = installed(left, a, 0x21)
    old_b = installed(right, b, 0x32)
    assert (quota(21), quota(22)) == (16384, 16384)
    write(a, 0x45)
    # Verify a real failed allocation without inferring it from a wait.
    # The worker's exact error is collected on clean detach; the usage and
    # name checks here cover the interval while it is still attached.
    with old_b.open('rb') as pinned:
        write(b, 0x56)
        new_b = installed(right, b, 0x56, old_b)
        until(lambda: not old_b.exists(), blog.read_text)
        assert right.packs() == {new_b}
        # A confirmed unlink is not physical allocation credit while another
        # descriptor holds the inode. Project accounting must count both.
        assert os.fstat(pinned.fileno()).st_nlink == 0
        assert quota(22) == 28672
    until(lambda: quota(22) == 16384, blog.read_text)
    for _ in range(20):
        exact(a, 0x45)
        exact(b, 0x56)
        assert left.packs() == {old_a} and quota(21) == 16384
        assert quota(22) == 16384
        time.sleep(0.03)
    print('16 KiB project stayed capped; sibling replaced its 12 KiB pack', flush=True)
    print('Sibling charged 28 KiB with old inode open, 16 KiB after close', flush=True)
assert 'Disk quota exceeded' in alog.read_text(), alog.read_text()
assert ' retired=1 ' in alog.read_text(), alog.read_text()
assert ' retired=2 ' in blog.read_text() and ' error=None' in blog.read_text(), blog.read_text()
assert not left.packs() and not right.packs()
assert (quota(21), quota(22)) == (4096, 4096)
for v, value in ((left, 0x45), (right, 0x56)):
    with v.attached('reopen', readonly=True) as (disk, _):
        exact(disk, value)
print('PASS: EDQUOT isolated to auxiliary copies; both authoritative members reopened exact', flush=True)
