#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Probe a disposable direct-I/O cache through an actual canonical ublk export."""

import argparse
from contextlib import contextmanager
import errno
import hashlib
import mmap
import os
from pathlib import Path
import re
import signal
import stat
import subprocess as sp
import tempfile
import time

BLOCK = 4096
CAPACITY = 8 << 20
# Offset divisible by both the exported block size and the member payload
# width, far from first/last sector probes by the host during disk discovery.
OFFSET = 8 * 63 * BLOCK
IDS = ('12' * 16, '23' * 16, '34' * 16)
DATA = hashlib.shake_256(b'disposable test payload').digest(BLOCK)


def ctl(cli, *args):
    p = sp.run([cli, *args], text=True, capture_output=True, timeout=30)
    assert p.returncode == 0, (args, p.stdout, p.stderr)
    return p.stdout


@contextmanager
def attachment(cli, root, phase, *args):
    pool, member, volume = IDS
    path = root / 'member'
    log = root / f'{phase}.log'
    prior = {p.name for p in Path('/sys/class/block').glob('ublkb*')}
    with log.open('xb') as f:
        owner = sp.Popen([cli, 'block', 'attach', f'{pool}/{volume}', '--canonical-member', member,
                          '--devices', path, *args], stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT)
    dev = None
    try:
        for _ in range(400):
            match = re.search(r'^tidefs ublk carrier: serving (/dev/ublkb[0-9]+)$', log.read_text(), re.M)
            if match:
                p = Path(match[1])
                assert p.name not in prior, p
                if p.exists() and stat.S_ISBLK(p.stat().st_mode):
                    dev = p
                    break
            if owner.poll() is not None:
                break
            time.sleep(.025)
        assert dev, log.read_text()
        base = Path('/sys/class/block') / dev.name
        assert int((base / 'size').read_text()) * 512 == CAPACITY
        assert int((base / 'ro').read_text()) == int('--read-only' in args)
        yield owner, dev
    finally:
        if owner.poll() is None:
            owner.send_signal(signal.SIGTERM)
            try:
                owner.wait(timeout=20)
            except sp.TimeoutExpired:
                owner.kill()
                owner.wait(timeout=10)
                raise
        assert owner.returncode == 0, log.read_text()
        if dev:
            assert not (Path('/sys/class/block') / dev.name).exists(), log.read_text()


def exact(dev, *, write=False, refuse=False):
    fd = os.open(dev, (os.O_RDWR if write else os.O_RDONLY) | os.O_DIRECT)
    try:
        with mmap.mmap(-1, BLOCK) as buf:
            if write:
                buf[:] = DATA
                assert os.pwritev(fd, [buf], OFFSET) == BLOCK
                os.fsync(fd)
            else:
                try:
                    assert os.preadv(fd, [buf], OFFSET) == BLOCK
                except OSError as error:
                    if not refuse or error.errno != errno.EIO:
                        raise
                    return
                assert not refuse and buf[:] == DATA
    finally:
        os.close(fd)


def cache_fd(owner, directory):
    matches = []
    for link in Path(f'/proc/{owner.pid}/fd').iterdir():
        if os.readlink(link).startswith(str(directory) + '/#'):
            flags = Path(f'/proc/{owner.pid}/fdinfo/{link.name}').read_text()
            assert int(re.search(r'^flags:\s+(\d+)$', flags, re.M)[1], 8) & os.O_DIRECT
            matches.append(link)
    assert len(matches) == 1, matches
    return matches[0]


def matching_frame(fd):
    image = os.pread(fd, os.fstat(fd).st_size, 0)
    # The first volume chunk is 4032 bytes at an aligned frame plus header.
    found = [i for i in range(0, len(image) - BLOCK + 1, BLOCK)
             if image[i:i + 8] == b'TIDEFRM\0' and image[i + 64:i + BLOCK] == DATA[:4032]]
    assert len(found) <= 1, found
    return found[0] if found else None


def catalog_frame(fd):
    # This fixture creates an append-only member. Decode just the location of
    # the catalog in its newest primary descriptor to inject a precise fault.
    rows = [os.pread(fd, BLOCK, at) for at in (BLOCK, BLOCK * 2)]
    root = max((row for row in rows if row.startswith(b'TIDEROOT')),
               key=lambda row: int.from_bytes(row[56:64], 'little'))
    at = int.from_bytes(root[136:144], 'little')
    assert at % BLOCK == 0 and os.pread(fd, 8, at) == b'TIDEFRM\0'
    return at


@contextmanager
def damage(fd, at):
    old = os.pread(fd, 1, at)
    assert len(old) == 1
    assert os.pwrite(fd, bytes([old[0] ^ 0x80]), at) == 1
    try:
        yield
    finally:
        assert os.pwrite(fd, old, at) == 1


def run(cli, scratch):
    assert os.geteuid() == 0 and not list(Path('/sys/class/block').glob('ublkb*')), 'use a disposable idle root guest'
    root = Path(tempfile.mkdtemp(prefix='flash-read-fixture-', dir=scratch))
    print(f'fixture: {root}', flush=True)
    directory = root / 'cache'
    directory.mkdir(mode=0o700)
    pool, member, volume = IDS
    path = root / 'member'
    ctl(cli, 'pool', 'create', pool, '--canonical-member', member, '--file-devices',
        '--member-bytes', '32MiB', '--devices', path)
    ctl(cli, 'volume', 'create', f'{pool}/{volume}', '--size', '8MiB',
        '--canonical-member', member, '--devices', path)
    with attachment(cli, root, 'seed') as (_, dev):
        exact(dev, write=True)
        exact(dev)
    with path.open('r+b', buffering=0) as backing:
        origin = matching_frame(backing.fileno())
        assert origin is not None
        catalog = catalog_frame(backing.fileno())
        with attachment(cli, root, 'raw', '--read-only') as (_, dev):
            exact(dev)
            with damage(backing.fileno(), origin + 64 + 3072):
                exact(dev, refuse=True)
        with attachment(cli, root, 'cache', '--read-only', '--read-cache-dir', directory) as (owner, dev):
            cache_link = cache_fd(owner, directory)
            assert not list(directory.iterdir())
            with cache_link.open('r+b', buffering=0) as cache:
                fd = cache.fileno()
                assert os.fstat(fd).st_size == 1 << 20
                assert matching_frame(fd) is None, 'fixture already warm before its first read'
                exact(dev)
                assert matching_frame(fd) is None, 'first observation wrote cache data'
                exact(dev)
                slot = matching_frame(fd)
                assert slot is not None, 'reused frame was not retained'
                with damage(backing.fileno(), origin + 64 + 3072):
                    exact(dev)
                    # No valid copy: the same open carrier must report EIO.
                    with damage(fd, slot + 64 + 3072):
                        exact(dev, refuse=True)
                exact(dev)
                with damage(fd, slot + 64 + 3072):
                    exact(dev)  # corrupt optional copy falls back to the exact member
                with damage(backing.fileno(), catalog + 64):
                    exact(dev, refuse=True)  # cached data conveys no view authority
                exact(dev)
            assert not list(directory.iterdir())
        assert not cache_link.exists()
        directory.rmdir()
        with attachment(cli, root, 'lost', '--read-only', '--read-cache-dir', directory) as (_, dev):
            exact(dev)
            with damage(backing.fileno(), origin + 64 + 3072):
                exact(dev, refuse=True)
        directory.mkdir(mode=0o700)
        with attachment(cli, root, 'fresh', '--read-only', '--read-cache-dir', directory) as (owner, dev):
            with cache_fd(owner, directory).open('rb', buffering=0) as cache:
                assert matching_frame(cache.fileno()) is None
                exact(dev)
                assert matching_frame(cache.fileno()) is None
    print('PASS: probation, verified hit, corrupt-copy fallback, exact refusal, cache loss and plain reopen')


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('cli', type=Path)
    p.add_argument('scratch', type=Path)
    a = p.parse_args()
    run(a.cli.resolve(strict=True), a.scratch.resolve(strict=True))
