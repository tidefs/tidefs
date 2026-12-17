#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check fsynced file images after FUSE owner loss, not a media cut."""

import argparse
import errno
import os
from pathlib import Path
import secrets
import signal
import subprocess as sp
import tempfile
import time

from mount_witness import require_mount


RUN = 32768
INITIAL = b'\xaa' * RUN
EXTENSION = b'\xbb' * RUN
REGROWTH = (
    ('foo', b'\xaa' * 65536 + b'\xbb' * 62464, 65536, 128000),
    ('bar', b'\xee' * 65536 + b'\xff' * 62464, 0, 259072),
)


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(cli, scratch, profile, workload='linked-append'):
    base = Path(tempfile.mkdtemp(prefix=f'{workload}-{profile}-', dir=scratch))
    print(f'{profile}: {base}', flush=True)
    member = base / 'member'
    with member.open('xb') as f:
        f.truncate(64 << 20)
    mount = base / 'mnt'
    mount.mkdir()
    name = workload + '-' + secrets.token_hex(6)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=secrets.token_hex(32))
    owner = None

    def ctl(*args):
        sp.run([cli, *args], env=env, stdin=sp.DEVNULL, check=True, timeout=30)

    def start(phase, *options):
        nonlocal owner
        with (base / f'{phase}.log').open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--exit-on-unmount',
                              '--mountpoint', mount, '--devices', member, '--fs-name', name,
                              '--options', 'noatime', *options], env=env, stdin=sp.DEVNULL,
                             stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 20
        while time.monotonic() < until and owner.poll() is None:
            if os.path.ismount(mount):
                fd = os.open(mount, os.O_RDONLY | os.O_DIRECTORY)
                try:
                    require_mount('fuse', name, str(mount), fd)
                    return fd
                except BaseException:
                    os.close(fd)
                    raise
            time.sleep(.025)
        raise RuntimeError(f'{phase}: FUSE mount not ready; see {base}')

    def close_writer_fd(fd):
        try:
            os.close(fd)
        except OSError as error:
            if owner is not None or error.errno != errno.ENOTCONN:
                raise

    def check_image(root_fd, leaf, inode, links, data):
        fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=root_fd)
        try:
            require_mount('fuse', name, str(mount), fd)
            st = os.fstat(fd)
            require((st.st_ino, st.st_nlink, st.st_size) == (inode, links, len(data)),
                    f'{leaf}: wrong inode, link count, or EOF: {st}')
            with os.fdopen(fd, 'rb', closefd=False) as file:
                observed = file.read(len(data) + 1)
            require(observed == data, f'{leaf}: wrong bytes')
            return observed
        finally:
            os.close(fd)

    def create(root, writers, leaf, data):
        fd = os.open(leaf, os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=root)
        writers.append(fd)
        require_mount('fuse', name, str(mount), fd)
        require(os.pwrite(fd, data, 0) == len(data), f'{leaf}: short initial write')
        os.fsync(fd)
        return fd, os.fstat(fd).st_ino

    def linked_append(root, writers):
        fd, inode = create(root, writers, 'foo', INITIAL)
        os.fsync(root)
        os.link('foo', 'bar', src_dir_fd=root, dst_dir_fd=root)
        os.fsync(root)
        check_image(root, 'bar', inode, 2, INITIAL)
        require(os.pwrite(fd, EXTENSION, RUN) == RUN, 'short extending write')
        os.fsync(fd)
        return [(leaf, inode, 2, INITIAL + EXTENSION) for leaf in ('foo', 'bar')]

    def truncate_regrowth(root, writers):
        files = [create(root, writers, leaf, data) for leaf, data, _, _ in REGROWTH]
        os.fsync(root)
        result = []
        for (leaf, data, cut, grow), (fd, inode) in zip(REGROWTH, files, strict=True):
            check_image(root, leaf, inode, 1, data)
            os.ftruncate(fd, cut)
            os.ftruncate(fd, grow)
            os.fsync(fd)
            result.append((leaf, inode, 1, data[:cut] + bytes(grow - cut)))
        return result

    try:
        ctl('pool', 'create', name, '--no-mount', '--file-devices', '--devices', member)
        options = ('--coherency', profile)
        if profile == 'writeback':
            options += ('--writeback-cache',)
        root_fd = start('initial', *options)
        writers = []
        try:
            if workload == 'linked-append':
                images = linked_append(root_fd, writers)
            else:
                images = truncate_regrowth(root_fd, writers)
            for image in images:
                check_image(root_fd, *image)
            # No writer release, parent sync or export after the final file sync.
            owner.kill()
            require(owner.wait(timeout=10) == -signal.SIGKILL, 'owner did not die by SIGKILL')
            owner = None
        finally:
            try:
                for fd in writers:
                    close_writer_fd(fd)
            finally:
                close_writer_fd(root_fd)
        sp.run(['umount', mount], check=True, timeout=10)
        root_fd = start('recovered', '--read-only', '--coherency', 'strict')
        try:
            require(os.fstatvfs(root_fd).f_flag & os.ST_RDONLY, 'recovery mount is not read-only')
            for leaf, inode, links, data in images:
                recovered = check_image(root_fd, leaf, inode, links, data)
                (base / f'{leaf}.recovered.bin').write_bytes(recovered)
                print(f'{profile}: {leaf} inode {inode}, {links} link(s), exact {len(data)} bytes', flush=True)
        finally:
            os.close(root_fd)
        ctl('pool', 'export', name)
        require(owner.wait(timeout=15) == 0 and not os.path.ismount(mount), 'recovery export failed')
        owner = None
    finally:
        # Clean up only the owner and mount of this private image.
        try:
            if os.path.ismount(mount):
                sp.run(['umount', mount], check=True, timeout=10)
        finally:
            if owner is not None:
                if owner.poll() is None:
                    owner.kill()
                owner.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--workload', choices=('linked-append', 'truncate-regrowth'),
                        default='linked-append')
    args = parser.parse_args()
    for profile in ('strict', 'writeback'):
        run(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), profile, args.workload)


if __name__ == '__main__':
    main()
