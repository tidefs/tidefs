#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare FIFO and pathname Unix socket aliases on ext4 and Linux FUSE."""
import argparse
from contextlib import chdir
import errno
import os
from pathlib import Path
import socket
import stat
import subprocess as sp
import tempfile

from symlink_hard_link import Pool, require_errno, require_private_runtime, sync_dirs


PAYLOAD = b'from the same endpoint\n'


def metadata(path):
    info = path.lstat()
    return (info.st_ino, info.st_mode, info.st_uid, info.st_gid), info.st_nlink


def make_alias(source, alias, kind, reference):
    identity, links = metadata(source)
    assert links == 1 and stat.S_IFMT(identity[1]) == kind, (source, identity, links)
    if reference:
        require_errno(errno.EOPNOTSUPP, os.link, source, alias)
        assert not alias.exists() and metadata(source) == (identity, 1)
    else:
        os.link(source, alias)
        assert metadata(source) == metadata(alias) == (identity, 2)
    return identity


def pipe_row(reference):
    source, alias = Path('pipe'), Path('aliases/pipe')
    os.mkfifo(source, 0o640)
    identity = make_alias(source, alias, stat.S_IFIFO, reference)
    if not reference:
        read_fd = os.open(alias, os.O_RDONLY | os.O_NONBLOCK)
        try:
            write_fd = os.open(source, os.O_WRONLY | os.O_NONBLOCK)
            try:
                source.unlink()
                assert not source.exists() and metadata(alias) == (identity, 1)
                assert os.write(write_fd, PAYLOAD) == len(PAYLOAD)
                assert os.read(read_fd, len(PAYLOAD)) == PAYLOAD
            finally:
                os.close(write_fd)
        finally:
            os.close(read_fd)
    return identity


def socket_row(reference):
    source, alias = Path('sock'), Path('aliases/sock')
    with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as listener:
        listener.settimeout(4)
        listener.bind(str(source))
        listener.listen(1)
        identity = make_alias(source, alias, stat.S_IFSOCK, reference)
        if not reference:
            source.unlink()
            assert not source.exists() and metadata(alias) == (identity, 1)
            with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as sender:
                sender.settimeout(4)
                sender.connect(str(alias))
                assert sender.send(PAYLOAD) == len(PAYLOAD)
                peer, _ = listener.accept()
                with peer:
                    peer.settimeout(4)
                    assert peer.recv(len(PAYLOAD) + 1) == PAYLOAD
    return identity


def exercise(root, reference=False, fuse=False):
    # AF_UNIX pathname length is limited, irrespective of the backing FS.
    with chdir(root):
        Path('aliases').mkdir()
        require_errno(errno.EPERM, os.link, 'aliases', 'dir-alias')
        if fuse:
            # Metadata-only test on the default nodev mount. Never open it.
            os.mknod('device', stat.S_IFCHR | 0o600, os.makedev(1, 3))
            require_errno(errno.EOPNOTSUPP, os.link, 'device', 'device-alias')
            assert not Path('device-alias').exists() and Path('device').stat().st_nlink == 1
        identities = (pipe_row(reference), socket_row(reference))
        sync_dirs(Path('aliases'), Path('.'))
        return identities


def verify_reopen(root, identities):
    with chdir(root):
        for name, identity in zip(('pipe', 'sock'), identities):
            assert not Path(name).exists()
            assert metadata(Path('aliases') / name) == (identity, 1)
        # The namespace record survives, not the closed listener.
        with socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET) as sender:
            sender.settimeout(4)
            require_errno(errno.ECONNREFUSED, sender.connect, 'aliases/sock')
        Path('aliases/pipe').unlink()
        Path('aliases/sock').unlink()
        sync_dirs(Path('aliases'))


def compare(cli, scratch, reference):
    require_private_runtime()
    fs = sp.check_output(['findmnt', '-rn', '-T', scratch, '-o', 'FSTYPE'], text=True, timeout=5).strip()
    assert fs == 'ext4', fs
    with tempfile.TemporaryDirectory(prefix='ipc-hard-link-', dir=scratch) as work:
        work = Path(work)
        ext4 = work / 'ext4'
        ext4.mkdir()
        verify_reopen(ext4, exercise(ext4))
        print('ext4: pipe and Unix socket traffic reached the same inode through the alias', flush=True)
        for profile in ('strict', 'writeback'):
            pool = Pool(cli, work / profile, b'w')
            options = ('--coherency', profile, '--options', 'noatime')
            if profile == 'writeback':
                options += ('--writeback-cache',)
            try:
                pool.seed()
                pool.mount('live', *options)
                uuid = pool.status()['pool_uuid']
                identities = exercise(pool.mnt, reference, fuse=True)
                if reference:
                    pool.export()
                    print(f'{profile}: stock rejected both IPC aliases with EOPNOTSUPP', flush=True)
                    continue
                pool.kill()
                pool.mount('recovery', *options)
                assert pool.status()['pool_uuid'] == uuid
                verify_reopen(pool.mnt, identities)
                pool.export()
                pool.mount('read-only', *options, '--read-only')
                assert list((pool.mnt / 'aliases').iterdir()) == []
                pool.export()
                print(f'{profile}: same live endpoints; exact inode metadata after owner loss and final unlink', flush=True)
            finally:
                pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--reference', action='store_true', help='require the old IPC inode refusals')
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    compare(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True), args.reference)
