# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise normal mounted import on both sides of reclaim format selection."""

import argparse
import os
import subprocess as sp
import tempfile
import time
from pathlib import Path


def run(args, area):
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='41' * 32)
    sp.run([args.fixture, 'coupled_reclaim_checkpoint_media', '--ignored', '--nocapture'],
           check=True, timeout=30, env=env | {'TIDEFS_TEST_DEBT_MEDIA': str(area)})
    mount = area / 'mount'
    mount.mkdir()

    def cold(member, *, read_only, mode=None, refusal=None):
        log = area / 'mount.log'
        flags = ['--read-only'] if read_only else []
        with log.open('wb') as out:
            owner = sp.Popen([args.cli, 'pool', 'import', 'tidefs', '--foreground', '--mountpoint',
                              mount, '--coherency', 'strict', '-o', 'noatime', *flags, '--devices', member],
                             env=env, stdin=sp.DEVNULL, stdout=out, stderr=out)
        try:
            deadline = time.monotonic() + 15
            while not mount.is_mount() and owner.poll() is None:
                assert time.monotonic() < deadline, log.read_text()
                time.sleep(.025)
            if refusal:
                assert not mount.is_mount() and owner.wait(timeout=5) != 0, log.read_text()
                text = log.read_text()
                assert any(expected in text for expected in refusal), text
                return next(line.strip() for line in text.splitlines()
                            if any(expected in line for expected in refusal))
            assert mount.is_mount(), log.read_text()
            assert {p.name for p in mount.iterdir()} == {'guard'}
            assert (mount / 'guard').read_bytes() == b'durable guard'
            assert (mount / 'guard').stat().st_mode & 0o777 == mode
            sp.run([args.cli, 'pool', 'export', 'tidefs'], check=True, timeout=15,
                   env=env, stdout=sp.DEVNULL)
            assert owner.wait(timeout=15) == 0, log.read_text()
        finally:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=15)
            if mount.is_mount():
                sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)
        assert not list(Path('/sys/fs/fuse/connections').iterdir())

    cold(area / 'staged', read_only=True, mode=0o600)
    cold(area / 'coupled', read_only=True, mode=0o640)
    print(cold(area / 'coupled', read_only=False,
               refusal=('selected reclaim debt format requires read-only open',)), flush=True)
    cold(area / 'coupled', read_only=True, mode=0o640)
    print('ordinary read-only FUSE recovered staged mode 0600 and selected mode 0640', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'fixture', 'scratch'):
        parser.add_argument(name, type=lambda p: Path(p).resolve(strict=True))
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    with tempfile.TemporaryDirectory(prefix='selected-debt.', dir=args.scratch) as root:
        run(args, Path(root))
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
