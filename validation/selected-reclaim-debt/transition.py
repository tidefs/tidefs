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
    sp.run([args.fixture, 'verified_flat_transition_media', '--ignored', '--nocapture'],
           check=True, timeout=30, env=env | {'TIDEFS_TEST_DEBT_MEDIA': str(area)})
    mount = area / 'mount'
    mount.mkdir()

    def cold(member, *, read_only, cli=args.cli, refusal=None):
        log = area / 'mount.log'
        flags = ['--read-only'] if read_only else []
        with log.open('wb') as out:
            owner = sp.Popen([cli, 'pool', 'import', 'tidefs', '--foreground', '--mountpoint',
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
            sp.run([cli, 'pool', 'export', 'tidefs'], check=True, timeout=15,
                   env=env, stdout=sp.DEVNULL)
            assert owner.wait(timeout=15) == 0, log.read_text()
        finally:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=15)
            if mount.is_mount():
                sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)
        assert not list(Path('/sys/fs/fuse/connections').iterdir())

    before, after = (area / name for name in ('before', 'after'))
    cold(before, read_only=True, cli=args.old_cli)
    cold(before, read_only=False, cli=args.old_cli)
    cold(before, read_only=True)
    cold(before, read_only=False)
    print('both CLI generations mount the flat predecessor in both modes', flush=True)
    cold(after, read_only=True)
    for read_only in (True, False):
        print(cold(after, read_only=read_only, cli=args.old_cli,
                   refusal=('unsupported Pool-root version',)), flush=True)
    print(cold(after, read_only=False,
               refusal=('selected reclaim debt format requires read-only open',)), flush=True)
    cold(after, read_only=True)
    print('selected format mounts read-only after all three refusals', flush=True)

    appended = area / 'appended'
    cold(appended, read_only=True)
    print(cold(appended, read_only=False,
               refusal=('selected reclaim debt format requires read-only open',)), flush=True)
    cold(area / 'fold-prepared', read_only=True)
    cold(area / 'folded', read_only=True, cli=args.mid_cli)
    print(cold(area / 'routed', read_only=True, cli=args.mid_cli,
               refusal=('invalid mounted reclaim index magic',)), flush=True)

    for name, offset_file in [('appended', 'batch-offset'), ('frozen', 'frozen-offset'), ('folded', 'inherited-offset'),
                              ('routed', 'routed-offset')]:
        member = area / name
        cold(member, read_only=True)
        offset = int((area / offset_file).read_text())
        with member.open('r+b', buffering=0) as disk:
            original = os.pread(disk.fileno(), 1, offset)
            assert len(original) == 1
            try:
                assert os.pwrite(disk.fileno(), bytes([original[0] ^ 1]), offset) == 1
                os.fsync(disk.fileno())
                print(cold(member, read_only=True, refusal=(
                    'checksum mismatch', 'strict read could not read every replicated placement target',)), flush=True)
            finally:
                assert os.pwrite(disk.fileno(), original, offset) == 1
                os.fsync(disk.fileno())
        cold(member, read_only=True)
        print(f'restored {name} batch mounts read-only', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'old_cli', 'mid_cli', 'fixture', 'scratch'):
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
