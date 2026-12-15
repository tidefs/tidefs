#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Prepare a disposable Pool for --block-space-refusal using native TideFS."""
import hashlib
import json
import os
import subprocess as sp
import sys
import time
from pathlib import Path

from boot import stop
from storage import command, provision, require


def prefill(cli, work):
    require(os.geteuid() == 0 and not any(work.iterdir()), 'need root and an empty disposable directory')
    os.umask(0o077)
    files, key, member = provision(cli, work, True, member_bytes=16 << 20)
    volume = command(cli, member, key, 'volume', 'create', 'cardfs/disk', '--size', '16MiB')
    mount, view = work / 'native', work / 'view'
    mount.mkdir()
    view.mkdir()
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=key.hex())

    def run(*args):
        sp.run([cli, *args], env=env, check=True, timeout=25, stdin=sp.DEVNULL)

    def available():
        stat = os.statvfs(view)
        return stat.f_bavail * stat.f_frsize

    with (work / 'owner.log').open('xb') as log:
        owner = sp.Popen([cli, 'pool', 'import', 'cardfs', '--foreground', '--exit-on-unmount',
                          '--mountpoint', mount, '--devices', member], env=env, stdin=sp.DEVNULL,
                         stdout=log, stderr=sp.STDOUT, start_new_session=True)
    try:
        until = time.monotonic() + 20
        while not mount.is_mount():
            require(owner.poll() is None and time.monotonic() < until, 'native mount not ready')
            time.sleep(.05)
        run('filesystem', 'mount', 'cardfs/parent/home', view)
        with (view / 'space-reservation').open('xb', buffering=0) as f:
            os.posix_fallocate(f.fileno(), 0, 1 << 20)
            os.fsync(f.fileno())
        # statvfs subtracts the unwritten extent's append cost, but block
        # edits also preserve its conversion workspace. Leave room for both
        # that workspace and the initial writes to the zeroout target.
        target = 2 << 20
        for i in range(32):
            size = min(512 << 10, available() - target) & ~4095
            if size <= 0:
                break
            data = hashlib.shake_256(f'fpga prefill {i}'.encode()).digest(size)
            with (view / f'occupant-{i}').open('xb', buffering=0) as f:
                require(f.write(data) == size, 'short prefill write')
                os.fsync(f.fileno())
        free = available()
        require(target - (64 << 10) <= free <= target + 4096, 'wrong prefill pressure')
        run('filesystem', 'umount', 'cardfs/parent/home')
        run('pool', 'export', 'cardfs')
        require(owner.wait(timeout=20) == 0 and not mount.is_mount() and not view.is_mount(),
                'native Pool did not export')
    finally:
        stop(owner)
        for path in (view, mount):
            if path.is_mount():
                sp.run(['umount', path], check=True, timeout=15)
    with (work / 'space.json').open('x') as out:
        json.dump(dict(file=files, root=key.hex(), volume=volume), out)
    print(f'Native prefill exported with {free} bytes available before export')


if __name__ == '__main__':
    if len(sys.argv) != 3:
        sys.exit(f'usage: {sys.argv[0]} TIDEFSCTL EMPTY_SCRATCH_DIRECTORY')
    prefill(Path(sys.argv[1]).resolve(strict=True), Path(sys.argv[2]).resolve(strict=True))
