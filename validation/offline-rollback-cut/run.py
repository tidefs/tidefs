#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check interrupted offline rollback through an installed Linux FUSE CLI."""

import argparse
import errno
import hashlib
import os
import re
import subprocess as sp
import tempfile
import time
from pathlib import Path


CHUNK = 128 * 1024
SIZE = 3 * CHUNK
SAVED = [(0, b'A' * CHUNK), (2 * CHUNK, b'Z' * CHUNK)]
LIVE = [(CHUNK, b'L' * CHUNK)]


def expected(regions):
    data = bytearray(SIZE)
    for offset, value in regions:
        data[offset:offset + len(value)] = value
    return data


def write_sparse(path, regions):
    with path.open('wb', buffering=0) as f:
        f.truncate(SIZE)
        for offset, value in regions:
            assert os.pwrite(f.fileno(), value, offset) == len(value)
        os.fsync(f.fileno())


def verify_sparse(path, regions, inode):
    with path.open('rb', buffering=0) as f:
        fd = f.fileno()
        st = os.fstat(fd)
        assert (st.st_size, st.st_ino) == (SIZE, inode), (st.st_size, st.st_ino)
        assert f.read() == expected(regions), f'data mismatch: {path.name}'
        start = 0
        for offset, value in regions:
            assert os.lseek(fd, start, os.SEEK_DATA) == offset, (start, offset)
            if start != offset:
                assert os.lseek(fd, start, os.SEEK_HOLE) == start, start
            start = offset + len(value)
            assert os.lseek(fd, offset, os.SEEK_HOLE) == start, start
        try:
            os.lseek(fd, start, os.SEEK_DATA)
        except OSError as err:
            assert err.errno == errno.ENXIO, err
        else:
            raise AssertionError('unexpected trailing extent')


class Case:
    def __init__(self, cli, tracer, scratch):
        self.cli = cli
        self.tracer = tracer
        self.work = Path(tempfile.mkdtemp(prefix='rollback-', dir=scratch))
        self.name = self.work.name.replace('-', '')
        self.mnt = self.work / 'mnt'
        self.mnt.mkdir()
        self.member = self.work / 'member.img'
        self.env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=os.urandom(32).hex(),
                        TIDEFS_CONTENT_CHUNK_SIZE=str(CHUNK))
        self.owner = None
        self.loop = None
        self.inode = None
        self.payload = self.mnt / 'payload'
        self.live_only = self.mnt / 'live-only'

    def ctl(self, *args):
        p = sp.run([self.cli, *args], env=self.env, stdout=sp.PIPE, stderr=sp.PIPE,
                   text=True, timeout=60)
        assert p.returncode == 0, (args, p.returncode, p.stdout, p.stderr)
        return p.stdout

    def source(self):
        return sp.run(['findmnt', '-rn', '-M', self.mnt, '-o', 'SOURCE,FSTYPE,OPTIONS'],
                      text=True, capture_output=True, timeout=5).stdout.split()

    def mount(self, phase, readonly=False, snapshot=False):
        assert self.owner is None and not self.source()
        cmd = [self.cli, 'pool', 'import', self.name, '--foreground', '--mountpoint', self.mnt,
               '--devices', self.loop, '--fs-name', self.name, '--options', 'noatime,dev,allow_other']
        if snapshot:
            assert readonly
            cmd = [self.cli, 'snapshot', 'export', self.name + '@retained', self.mnt,
                   '--devices', self.loop]
        elif readonly:
            cmd += ['--read-only']
        log = self.work / f'{phase}.fuse.log'
        with log.open('xb') as f:
            self.owner = sp.Popen(cmd, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT, env=self.env)
        end = time.monotonic() + 30
        while time.monotonic() < end and self.owner.poll() is None:
            row = self.source()
            if row:
                assert row[1] == 'fuse' and (snapshot or row[0] == self.name), row
                assert ('ro' if readonly else 'rw') in row[2].split(','), row
                return
            time.sleep(.05)
        raise AssertionError(log.read_text())

    def unmount(self):
        row = self.source()
        if row:
            assert row[1] == 'fuse', row
            sp.run(['fusermount3', '-u', '--', self.mnt], check=True, timeout=15)
        assert not self.source()

    def join_owner(self):
        assert self.owner.wait(timeout=20) == 0 and not self.source()
        self.owner = None

    def export(self):
        self.ctl('pool', 'export', self.name, '--devices', self.loop)
        self.join_owner()

    def sync_directory(self):
        fd = os.open(self.mnt, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def verify(self, restored):
        verify_sparse(self.payload, SAVED if restored else LIVE, self.inode)
        assert {p.name for p in self.mnt.iterdir()} == (
            {'payload'} if restored else {'payload', 'live-only'})
        if not restored:
            assert self.live_only.read_bytes() == b'live only\n'

    def seed(self):
        with self.member.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 512 << 20)
        self.loop = sp.check_output(['losetup', '--find', '--show', self.member],
                                    text=True, timeout=15).strip()
        sp.run(['udevadm', 'settle', '--timeout=10'], check=True, timeout=15)
        self.ctl('pool', 'create', self.name, '--no-mount', '--devices', self.loop)
        self.mount('seed')
        write_sparse(self.payload, SAVED)
        self.sync_directory()
        self.inode = self.payload.stat().st_ino
        self.verify(True)
        self.ctl('snapshot', 'create', self.name + '@retained')
        write_sparse(self.payload, LIVE)
        with self.live_only.open('wb', buffering=0) as f:
            assert f.write(b'live only\n') == 10
            os.fsync(f.fileno())
        self.sync_directory()
        self.verify(False)
        self.export()

    def rollback(self, phase, cuts):
        argv = ['snapshot', 'rollback', self.name + '@retained', '--devices', self.loop]
        if phase == 'acknowledged':
            report = self.ctl(*argv)
            assert "rolled back to snapshot 'retained'" in report, report
            print(report.strip(), flush=True)
            return
        arm, cut = cuts[phase]
        p = sp.run([self.tracer, self.cli, arm, cut, phase, '--', self.cli, *argv],
                   text=True, timeout=60, capture_output=True, env=self.env)
        (self.work / 'cut.stdout').write_text(p.stdout)
        (self.work / 'cut.stderr').write_text(p.stderr)
        assert p.returncode == 0, (p.returncode, p.stdout, p.stderr)
        assert "rolled back to snapshot" not in p.stdout, p.stdout
        mark = [line for line in p.stderr.splitlines() if line.startswith('CUT ')]
        assert len(mark) == 1 and re.fullmatch(rf'CUT {phase} pid=[0-9]+ address=0x[0-9a-f]+', mark[0]), p.stderr
        print(mark[0], flush=True)

    def cleanup(self):
        if self.owner is not None and self.owner.poll() is None:
            self.owner.kill()
            assert self.owner.wait(timeout=15) == -9
        self.unmount()
        if self.loop is not None:
            mapped = sp.check_output(['losetup', '-j', self.member], text=True, timeout=5)
            assert mapped.startswith(self.loop + ':'), mapped
            sp.run(['losetup', '-d', self.loop], check=True, timeout=15)
            end = time.monotonic() + 10
            while sp.check_output(['losetup', '-j', self.member], text=True, timeout=5):
                assert time.monotonic() < end, f'loop still bound to {self.member}'
                time.sleep(.05)


def offset(binary, name):
    pattern = re.compile(r'^([0-9a-f]+) [tT] ' + re.escape(name) + r'(?:::h[0-9a-f]+)?$')
    nm = sp.check_output(['nm', '-an', '--demangle', binary], text=True, timeout=15)
    offsets = [match[1] for line in nm.splitlines() if (match := pattern.fullmatch(line))]
    assert len(offsets) == 1, (name, offsets)
    return offsets[0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path, help='installed, unstripped Nix tidefsctl')
    parser.add_argument('tracer', type=Path, help='compiled cut-at-symbol helper')
    parser.add_argument('scratch', type=Path, help='existing private scratch directory on the QA host')
    args = parser.parse_args()
    assert __debug__ and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    cli, tracer, scratch = (p.resolve(strict=True) for p in (args.binary, args.tracer, args.scratch))
    assert os.access(cli, os.X_OK) and os.access(tracer, os.X_OK) and scratch.is_dir()
    os.umask(0o077)
    for label, path in (("cli", cli), ("tracer", tracer)):
        with path.open("rb") as f:
            print(f"INPUT {label}={path} sha256={hashlib.file_digest(f, 'sha256').hexdigest()}", flush=True)
    stage = offset(cli, 'tidefs_local_filesystem::persistence::'
                   'persist_state_with_runtime_at_transaction_and_snapshot_rewrites')
    publish = offset(cli, 'tidefs_pool_runtime::PoolRuntime::try_publish_combined_filesystem_checkpoint')
    export = offset(cli, 'tidefs_pool_import::PoolImportOwner::export_offline')
    cuts = {'before-publication': (stage, publish), 'after-publication': (publish, export)}
    for phase, (arm, cut) in cuts.items():
        print(f'BOUNDARY {phase} arm=0x{arm} cut=0x{cut}', flush=True)
    for phase in ('before-publication', 'after-publication', 'acknowledged'):
        case = Case(cli, tracer, scratch)
        print(f'CASE {phase} {case.work}', flush=True)
        try:
            case.seed()
            case.rollback(phase, cuts)
            case.mount('live-reopen', readonly=True)
            case.verify(phase != 'before-publication')
            case.export()
            if phase != 'acknowledged':
                # The retained snapshot requires EXPORTED labels. Verify
                # the crash outcome before a writable owner changes them.
                case.mount('recovery-export')
                case.verify(phase != 'before-publication')
                case.export()
            case.mount('snapshot-reopen', readonly=True, snapshot=True)
            case.verify(True)
            case.unmount()
            case.join_owner()
        finally:
            case.cleanup()
        case.member.unlink()
        print(f'EXACT {phase} live-and-retained-sparse-bytes-inode-holes', flush=True)
    print('INSTALLED-OFFLINE-ROLLBACK-CUTS-PASS', flush=True)


if __name__ == '__main__':
    main()
