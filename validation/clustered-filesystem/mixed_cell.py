# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Share the last node RAM cell between real local and clustered mounts."""
from contextlib import contextmanager, ExitStack
import errno
import fcntl
import os
from pathlib import Path
import runpy
import subprocess as sp
import time

from seed import require

SLOT = Path('/run/tidefs/cache-ram/slot-0')
CELLS = 320  # 40 MiB / 128 KiB


def require_errno(code, op):
    try:
        op()
    except OSError as error:
        require(error.errno == code, f'expected errno {code}, got {error}')
    else:
        raise AssertionError(f'operation succeeded instead of errno {code}')


class MixedCell:
    def __init__(self, cli, work):
        require(os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
                and not SLOT.parent.exists()
                and sp.check_output(['findmnt', '-rnf', '-T', '/run', '-o', 'TARGET,FSTYPE,PROPAGATION'],
                                    text=True).split() == ['/run', 'tmpfs', 'private'],
                'mixed cell needs a fresh private tmpfs at /run')
        scripts = Path(__file__).resolve().parents[1]
        helpers = runpy.run_path(str(scripts / 'mounted-ram-admission' / 'run.py'))
        self.mounted = helpers['mounted']
        self.cli = cli
        self.saved = helpers['Pool'](cli, work / 'local', b's')
        self.changed = b'x' * len(self.saved.payload)

    def seed(self):
        self.saved.seed()
        self.saved.mount('create-snapshot')
        self.saved.ctl('snapshot', 'create', f'{self.saved.name}@retained')
        with self.saved.file.open('wb', buffering=0) as f:
            require(f.write(self.changed) == len(self.changed), 'short live write')
            os.fsync(f.fileno())
        self.saved.export()
        member = self.saved.row / 'store' / '.tidefs-devices' / 'data0.img'
        member.parent.mkdir(parents=True)
        os.link(self.saved.member, member)
        sp.run([self.cli, 'pool', 'cache-ram-slots', '1', '--initialize'], check=True, timeout=10)

    def locks(self):
        dev = SLOT.stat()
        identity = (os.major(dev.st_dev), os.minor(dev.st_dev), dev.st_ino)
        rows = set()
        for line in Path('/proc/locks').read_text().splitlines():
            fields = line.split()
            if fields[1:4] != ['OFDLCK', 'ADVISORY', 'WRITE']:
                continue
            major, minor, inode = fields[5].split(':')
            if (int(major, 16), int(minor, 16), int(inode)) == identity:
                require(fields[6] == fields[7], f'unexpected OFD range: {line}')
                rows.add(int(fields[6]))
        return rows

    def assert_owner(self):
        rows = self.locks()
        require(sum(cell < CELLS for cell in rows) == 1 and len(rows) == 2,
                f'expected one payload cell plus one dataset lock, got {rows}')
        return rows

    @contextmanager
    def snapshot(self, phase, admission):
        saved = self.saved
        log = saved.row / f'{phase}.log'
        with log.open('xb') as f:
            saved.owner = sp.Popen([self.cli, 'snapshot', 'export', f'{saved.name}@retained', saved.mnt,
                                    '--store', saved.row / 'store'], stdin=sp.DEVNULL, stdout=f,
                                   stderr=sp.STDOUT, env=saved.env)
        deadline = time.monotonic() + 30
        try:
            while not self.mounted(saved.mnt):
                require(saved.owner.poll() is None and time.monotonic() < deadline, log.read_text())
                time.sleep(.025)
            require(f'snapshot export: cache host admission {admission}' in log.read_text(), log.read_text())
            with saved.file.open('rb', buffering=0) as f:
                fd = f.fileno()
                require(os.pread(fd, len(saved.payload) + 1, 0) == saved.payload, 'wrong snapshot bytes')
                yield fd
        finally:
            if self.mounted(saved.mnt):
                sp.run(['umount', '--no-canonicalize', saved.mnt], check=True, timeout=15)
                require(saved.owner.wait(timeout=30) == 0 and not self.mounted(saved.mnt), log.read_text())
                saved.owner = None

    def compete(self, mount, first, expected, descriptors):
        def capture(stack):
            fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
            stack.callback(os.close, fd)
            require(os.listdir(fd) == expected, 'wrong clustered directory')
            return fd

        with SLOT.open('r+b') as blocker:
            # POSIX byte-range locks conflict with OFD locks. Leave one cell
            # free; the snapshot and the cluster mount must take it themselves.
            fcntl.lockf(blocker, fcntl.LOCK_EX | fcntl.LOCK_NB, CELLS - 1, 0)
            if first == 'snapshot':
                with self.snapshot('first', 'reserved') as fd:
                    before = self.assert_owner()
                    require_errno(errno.ENOMEM, lambda: os.listdir(mount))
                    require(before == self.assert_owner(), 'cluster changed the snapshot charge')
                    require(os.pread(fd, len(self.saved.payload), 0) == self.saved.payload,
                            'snapshot lost exact data after clustered refusal')
                require(not self.locks(), 'snapshot unmount leaked its charge')
            else:
                with ExitStack() as original:
                    fd = capture(original)
                    before = self.assert_owner()
                    with self.snapshot('second', 'bypassed'):
                        require(before == self.assert_owner() and os.listdir(fd) == expected,
                                'snapshot bypass changed the clustered charge or listing')
                require(not self.locks(), 'directory close leaked its charge')
                with self.snapshot('retry', 'reserved'):
                    self.assert_owner()
                require(not self.locks(), 'snapshot retry leaked its charge')
            held = capture(descriptors)
            self.cluster_locks = self.assert_owner()
            require(CELLS - 1 in self.cluster_locks, 'cluster did not obtain the last node cell')
        print(f'{first} first: one shared payload cell, exact reads, release and reuse without remount', flush=True)
        return held
