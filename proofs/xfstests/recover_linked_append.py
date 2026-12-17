#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check generic/090's linked inode after one FUSE owner loss, not a media cut."""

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


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(cli, scratch, profile):
    base = Path(tempfile.mkdtemp(prefix=f'linked-append-{profile}-', dir=scratch))
    print(f'{profile}: {base}', flush=True)
    member = base / 'member'
    with member.open('xb') as f:
        f.truncate(64 << 20)
    mount = base / 'mnt'
    mount.mkdir()
    name = 'linked-append-' + secrets.token_hex(6)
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

    def check_link(root_fd, leaf, inode, data):
        fd = os.open(leaf, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=root_fd)
        try:
            require_mount('fuse', name, str(mount), fd)
            st = os.fstat(fd)
            require((st.st_ino, st.st_nlink, st.st_size) == (inode, 2, len(data)),
                    f'{leaf}: wrong inode, link count, or EOF: {st}')
            with os.fdopen(fd, 'rb', closefd=False) as file:
                observed = file.read(len(data) + 1)
            require(observed == data, f'{leaf}: wrong bytes')
            return observed
        finally:
            os.close(fd)

    try:
        ctl('pool', 'create', name, '--no-mount', '--file-devices', '--devices', member)
        options = ('--coherency', profile)
        if profile == 'writeback':
            options += ('--writeback-cache',)
        root_fd = start('initial', *options)
        try:
            fd = os.open('foo', os.O_RDWR | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=root_fd)
            try:
                inode = os.fstat(fd).st_ino
                require(os.pwrite(fd, INITIAL, 0) == RUN, 'short initial write')
                os.fsync(fd)
                os.fsync(root_fd)
                os.link('foo', 'bar', src_dir_fd=root_fd, dst_dir_fd=root_fd)
                os.fsync(root_fd)
                check_link(root_fd, 'bar', inode, INITIAL)
                require(os.pwrite(fd, EXTENSION, RUN) == RUN, 'short extending write')
                os.fsync(fd)
                for leaf in ('foo', 'bar'):
                    check_link(root_fd, leaf, inode, INITIAL + EXTENSION)
                # No release, parent sync or export after the final file sync.
                owner.kill()
                require(owner.wait(timeout=10) == -signal.SIGKILL, 'owner did not die by SIGKILL')
                owner = None
            finally:
                close_writer_fd(fd)
        finally:
            close_writer_fd(root_fd)
        sp.run(['umount', mount], check=True, timeout=10)
        root_fd = start('recovered', '--read-only', '--coherency', 'strict')
        try:
            require(os.fstatvfs(root_fd).f_flag & os.ST_RDONLY, 'recovery mount is not read-only')
            for leaf in ('foo', 'bar'):
                recovered = check_link(root_fd, leaf, inode, INITIAL + EXTENSION)
                (base / f'{leaf}.recovered.bin').write_bytes(recovered)
        finally:
            os.close(root_fd)
        ctl('pool', 'export', name)
        require(owner.wait(timeout=15) == 0 and not os.path.ismount(mount), 'recovery export failed')
        owner = None
        print(f'{profile}: both links to inode {inode} recovered exactly {2 * RUN} bytes', flush=True)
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
    args = parser.parse_args()
    for profile in ('strict', 'writeback'):
        run(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), profile)


if __name__ == '__main__':
    main()
