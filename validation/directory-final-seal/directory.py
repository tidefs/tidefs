#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure mkdir plus directory fsync on disposable mounted singleton Pools."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from math import ceil
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
from threading import Barrier
import time

p = argparse.ArgumentParser(description=__doc__)
p.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
p.add_argument('role', choices=('tidefs', 'zfs'))
p.add_argument('clients', type=int, choices=(1, 4))
p.add_argument('--trace', action='store_true')
a = p.parse_args()
assert os.geteuid() == 0 and os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
assert sp.check_output(['findmnt', '-rn', '-M', '/run/tidefs', '-o', 'FSTYPE'], text=True).strip() == 'tmpfs'
assert not list(Path('/sys/fs/fuse/connections').iterdir())

def call(*argv, **kw):
    return sp.check_output(argv, stderr=sp.STDOUT, text=True, timeout=30, **kw).strip()

with tempfile.TemporaryDirectory(prefix='dirseal-', dir=os.environ['TMPDIR']) as path:
    work = Path(path)
    member, mount, arm, report, so = (work / key for key in ('member', 'mount', 'arm', 'owner', 'trace.so'))
    mount.mkdir()
    with member.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 512 << 20)
    pool = 'dirseal' + secrets.token_hex(4)
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env['TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'] = '42' * 32
    owner = None
    zfs_created = False
    rows = [f'entry-{i:02}' for i in range(32)]
    ready = Barrier(a.clients + 1)

    def ctl(*argv):
        return call(a.cli, 'pool', *argv, env=env)

    def attach(*flags):
        log = report.open('ab')
        e = env | {'LD_PRELOAD': str(so), 'QA_MEMBER': str(member), 'QA_ARM': str(arm)} if a.trace and not flags else env
        with log:
            proc = sp.Popen([a.cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mount,
                             '--options', 'noatime', *flags, '--devices', member], stdout=log, stderr=log, env=e)
        until = time.monotonic() + 15
        while time.monotonic() < until and proc.poll() is None:
            if os.path.ismount(mount):
                return proc
            time.sleep(.025)
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=5)
        raise AssertionError(report.read_text())

    def worker(names):
        fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            ready.wait(timeout=10)
            times = []
            for name in names:
                start = time.monotonic()
                os.mkdir(name, 0o750, dir_fd=fd)
                os.fsync(fd)
                times.append(time.monotonic() - start)
            return times
        finally:
            os.close(fd)

    def ticks():
        return list(map(int, Path('/proc/stat').read_text().splitlines()[0].split()[1:9]))

    try:
        if a.role == 'zfs':
            assert not a.trace and not call('zpool', 'list', '-Ho', 'name')
            assert Path('/sys/module/zfs/parameters/zfs_nocacheflush').read_text().strip() == '0'
            call('zpool', 'create', '-o', 'ashift=12', '-o', 'cachefile=none', '-m', mount, '-O', 'atime=off',
                 '-O', 'checksum=blake3', '-O', 'compression=off', '-O', 'dedup=off', '-O', 'sync=standard', pool, member)
            zfs_created = True
        else:
            if a.trace:
                call('cc', '-shared', '-fPIC', '-O2', '-Wall', '-Wextra', '-Werror', '-o', so,
                     Path(__file__).with_name('sync-count.c'), '-ldl')
            ctl('create', pool, '--no-mount', '--file-devices', '--devices', member)
            owner = attach()
        assert os.path.ismount(mount)
        guard = mount / 'guard'
        with guard.open('xb') as f:
            f.write(b'unchanged')
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        with ThreadPoolExecutor(a.clients) as t:
            jobs = [t.submit(worker, rows[i::a.clients]) for i in range(a.clients)]
            if a.trace:
                arm.touch()
            start, before = time.monotonic(), ticks()
            ready.wait(timeout=10)
            times = [n for j in jobs for n in j.result(timeout=90)]
            elapsed = time.monotonic() - start
            after = ticks()
            arm.unlink(missing_ok=True)
        if zfs_created:
            call('zpool', 'export', pool)
            zfs_created = False
            call('zpool', 'import', '-o', 'readonly=on', '-o', 'cachefile=none', '-d', member, pool)
            zfs_created = True
        else:
            owner.kill()
            assert owner.wait(timeout=10) == -9
            call('umount', '--lazy', '--no-canonicalize', mount)
            owner = attach('--read-only')
        for _ in range(2):
            assert {p.name for p in mount.iterdir()} == set(rows) | {'guard'}
            assert guard.read_bytes() == b'unchanged'
            for name in rows:
                entry = mount / name
                assert entry.is_dir() and entry.stat().st_mode & 0o777 == 0o750 and not any(entry.iterdir())
        if owner is not None:
            ctl('export', pool)
            assert owner.wait(timeout=10) == 0
        output = dict(clients=a.clients, checked_dirs=len(rows), operations_s=len(rows)/elapsed,
                      p95_ms=1000*sorted(times)[ceil(.95*len(times))-1], steal_pct=100*(after[7]-before[7])/max(1,sum(after)-sum(before)))
        if a.trace:
            log = report.read_text()
            output.update(member_fsync=log.count('QA_FSYNC\n'), member_fdatasync=log.count('QA_FDATASYNC\n'))
        print(json.dumps(output), flush=True)
    except BaseException:
        if report.exists():
            print(report.read_text()[-5000:], flush=True)
        raise
    finally:
        if zfs_created:
            call('zpool', 'export', pool)
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=10)
        if os.path.ismount(mount):
            call('umount', '--lazy', '--no-canonicalize', mount)
