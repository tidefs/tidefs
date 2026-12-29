# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check physical READs for an isolated, mounted, named ublk volume on a raw mirror."""
import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import stat
import subprocess

BLOCK = 4096
MARKER = b'tidefs test-only mounted mirror volume payload 3f34c726'
DATA = MARKER + hashlib.shake_256(b'volume read exact seed').digest(BLOCK - len(MARKER))


def descriptor_read(fd, count, offset):
    with mmap.mmap(-1, count) as page:
        got = os.preadv(fd, [page], offset)
        assert got == count, (got, count, offset)
        return page[:got]


def status(args):
    report = json.loads(subprocess.check_output([args.ctl, 'pool', 'status', args.pool, '--json'], timeout=3))
    assert report['mountpoint'] == str(args.mount) and args.mount.is_mount(), report
    host = report['host_io']
    assert host['provider_pid'] == args.provider_pid and not host['lost'], host
    assert args.disk.name.startswith('ublkb') and stat.S_ISBLK(args.disk.stat().st_mode)
    return host


def require_projection(args, fd, expected):
    # No root lookup, member read or local zero-filled completion may
    # substitute for service of this complete private interval.
    before = status(args)['lanes']['read']
    assert descriptor_read(fd, len(expected), 0) == expected
    after = status(args)['lanes']['read']
    assert after['member_terminal'] == before['member_terminal'], (before, after)
    assert after['window_terminal'] == before['window_terminal'] + 1, (before, after)
    print('private volume READ', before, after)


def expect_read_eio(fd):
    try:
        descriptor_read(fd, BLOCK, 0)
    except OSError as error:
        assert error.errno == errno.EIO, error
    else:
        raise AssertionError('mirror served a payload whose peer frame failed')


def damage_peer(args, fd):
    # Mutate only a disposable regular-file member, behind TideFS, to
    # simulate a latent error. The index, other replica, and receipt have
    # not changed; in particular this is not a degraded import.
    assert args.disposable_peer is not None
    flags = os.O_RDWR | os.O_NOFOLLOW
    member = os.open(args.disposable_peer, flags)
    try:
        st = os.fstat(member)
        assert stat.S_ISREG(st.st_mode) and st.st_size <= 1024**3
        with mmap.mmap(member, 0, access=mmap.ACCESS_READ) as media:
            at = media.find(DATA)
            assert at >= 0 and media.find(DATA, at + BLOCK) < 0, 'need one uniquely seeded peer frame'
        before = status(args)['lanes']['read']['member_terminal']
        damaged = bytes([DATA[0] ^ 1])
        assert os.pwrite(member, damaged, at) == 1
        try:
            os.fdatasync(member)
            expect_read_eio(fd)
            after = status(args)['lanes']['read']['member_terminal']
            # Both-member map evidence and the failing allocation request
            # must actually use the host service, not guarded fallback.
            assert after >= before + 4, (before, after)
        finally:
            assert os.pwrite(member, DATA[:1], at) == 1
            os.fdatasync(member)
        assert descriptor_read(fd, BLOCK, 0) == DATA
    finally:
        os.close(member)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('stage', choices=['seed', 'read', 'damage-peer'])
    parser.add_argument('ctl')
    parser.add_argument('pool')
    parser.add_argument('mount', type=Path)
    parser.add_argument('disk', type=Path)
    parser.add_argument('provider_pid', type=int)
    parser.add_argument('--disposable-peer', type=Path)
    args = parser.parse_args()
    status(args)
    fd = os.open(args.disk, os.O_DIRECT | (os.O_RDWR if args.stage == 'seed' else os.O_RDONLY))
    try:
        if args.stage == 'seed':
            require_projection(args, fd, bytes(2 * BLOCK))
            with mmap.mmap(-1, BLOCK) as page:
                page[:] = DATA
                assert os.pwritev(fd, [page], 0) == BLOCK
            require_projection(args, fd, DATA + bytes(BLOCK))
            os.fsync(fd)
        elif args.stage == 'read':
            before = status(args)['lanes']['read']
            assert descriptor_read(fd, 2 * BLOCK, 0) == DATA + bytes(BLOCK)
            after = status(args)['lanes']['read']
            assert after['member_terminal'] >= before['member_terminal'] + 4, (before, after)
            assert after['window_terminal'] == before['window_terminal'], (before, after)
            print('exact data plus hole, both member READ turns', before, after)
        else:
            damage_peer(args, fd)
    finally:
        os.close(fd)


if __name__ == '__main__':
    main()
