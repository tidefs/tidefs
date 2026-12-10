#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check offline canonical filesystem identity after real Linux FUSE writes."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import subprocess as sp
import time

POOL = '07070707070707070707070707070707'
FS = '04040404040404040404040404040404'
DATA = b'canonical filesystem seed contents' * 13
OTHER = bytes(reversed(DATA))


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def durable(path, data):
    with path.open('wb') as file:
        file.write(data)
        file.flush()
        os.fsync(file.fileno())


def fingerprint(path):
    with path.open('rb') as file:
        return hashlib.file_digest(file, 'sha256').hexdigest()


class Lab:
    def __init__(self, cli, work):
        self.cli, self.work = cli, work

    def run(self, *args, check=True):
        p = sp.run([self.cli, *args], stdout=sp.PIPE, stderr=sp.PIPE, timeout=15, check=False)
        if check:
            require(p.returncode == 0, f'{args}: {p.stderr.decode(errors="replace")}')
        return p

    def member(self, label):
        device = self.work / f'member-{label}'
        ident = (f'{label:02x}') * 16
        return device, ('--canonical-member', ident, '--devices', device)

    def init(self, label):
        _, common = self.member(label)
        self.run('pool', 'create', POOL, *common, '--file-devices', '--member-bytes', '8388608')
        self.run('filesystem', 'create', f'{POOL}/{FS}', *common)

    def probe_args(self, label, mount, mode):
        _, common = self.member(label)
        return ('filesystem', 'probe-canonical-fuse', POOL, mount, *common,
                '--filesystem', FS, mode)

    @contextmanager
    def mounted(self, label):
        mount = self.work / f'mount-{label}'
        mount.mkdir(exist_ok=True)
        with (self.work / f'fuse-{label}.log').open('ab') as log:
            p = sp.Popen([self.cli, *self.probe_args(label, mount, '--canonical-edit')],
                         stdout=log, stderr=log)
            try:
                deadline = time.monotonic() + 10
                while not mount.is_mount():
                    require(p.poll() is None and time.monotonic() < deadline,
                            f'canonical mount failed: {log.name}')
                    time.sleep(.025)
                yield mount
            finally:
                try:
                    if mount.is_mount():
                        sp.run(['umount', mount], timeout=10, check=True)
                    elif p.poll() is None:
                        p.terminate()
                    require(p.wait(timeout=10) == 0, f'canonical mount exit: {log.name}')
                finally:
                    if p.poll() is None:
                        p.kill()
                        p.wait()

    def seed(self, label, dataset=FS, refuse=None):
        path, common = self.member(label)
        before = None if refuse == 'MemberBusy' else fingerprint(path)
        p = self.run('cluster', 'filesystem-seed', f'{POOL}/{dataset}', *common, check=False)
        if before is not None:
            require(fingerprint(path) == before, 'inspection changed the member')
        if refuse:
            require(p.returncode == 1 and not p.stdout and refuse in p.stderr.decode(),
                    f'expected {refuse}: {p.returncode} {p.stdout!r} {p.stderr!r}')
            return None
        require(p.returncode == 0, p.stderr.decode(errors='replace'))
        report = json.loads(p.stdout)
        require(report.keys() == {'pool_id', 'dataset_id', 'root'} and report['pool_id'] == POOL
                and report['dataset_id'] == FS and len(bytes.fromhex(report['root'])) == 32,
                'bad seed report')
        return report['root']

    def physical_root(self, label):
        _, common = self.member(label)
        report = json.loads(self.run('pool', 'status', POOL, *common, '--json').stdout)
        return report['root_digest']


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=lambda p: Path(p).resolve(strict=True))
    p.add_argument('work', type=lambda p: Path(p).resolve())
    opts = p.parse_args()
    os.umask(0o077)
    opts.work.mkdir()
    lab = Lab(opts.cli, opts.work)
    for i in (1, 2):
        lab.init(i)
        with lab.mounted(i) as mount:
            f = mount / 'source'
            durable(f, DATA)
            os.link(f, mount / 'alias')
            require((mount / 'alias').stat().st_ino == f.stat().st_ino, 'hard link lost')
            lab.seed(i, refuse='MemberBusy')
            if i == 2:
                durable(f, OTHER)
                durable(f, DATA)
                require(f.read_bytes() == DATA, 'payload restore failed')
    first, second = (lab.seed(i) for i in (1, 2))
    require(first == second and lab.physical_root(1) != lab.physical_root(2),
            'different physical roots did not yield the same logical root')
    print(f'independent members: one logical root {first}', flush=True)
    with lab.mounted(2) as mount:
        durable(mount / 'source', OTHER)
    require(lab.seed(2) != first, 'changed bytes were not bound')
    with lab.mounted(2) as mount:
        durable(mount / 'source', DATA)
        os.rename(mount / 'alias', mount / 'new-alias')
    require(lab.seed(2) != first, 'changed name was not bound')
    lab.seed(1, dataset='ff' * 16, refuse='FilesystemNotFound')
    file, _ = lab.member(1)
    image = bytearray(file.read_bytes())
    off = image.find(DATA)
    require(off >= 0 and image.find(DATA, off + 1) == -1, 'ambiguous data frame for corruption')
    image[off] ^= 0x80
    file.write_bytes(image)
    lab.seed(1, refuse='DigestMismatch')
    print('busy custody, wrong dataset and corrupt data refused; name and data changes bound', flush=True)


if __name__ == '__main__':
    main()
