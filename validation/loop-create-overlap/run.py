# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import fcntl
import hashlib
import os
import pathlib
import re
import struct
import subprocess as sp
import sys

if len(sys.argv) != 3:
    raise SystemExit(f"usage: {sys.argv[0]} CLI SCRATCH")
cli, directory = map(pathlib.Path, sys.argv[1:])
cli = str(cli.resolve(strict=True))
scratch = directory.resolve(strict=True)
if not scratch.is_dir() or scratch.stat().st_uid != os.geteuid() or scratch.stat().st_mode & 0o077 or any(scratch.iterdir()):
    raise SystemExit("scratch directory must be empty, private, and owned by the caller")


def check_case(root, case):
    MiB = 1024**2
    image = root / 'media.img'
    with image.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 256 * MiB)
        for pos in (0, 24, 80, 95, 96, 142, 159, 192, 250):
            f.seek(pos * MiB + 8192)
            f.write(hashlib.shake_256(f'private-guard-{pos}'.encode()).digest(4096))
        f.flush()
        os.fsync(f.fileno())
    link = root / 'second-name.img'
    os.link(image, link)
    s = image.stat()
    assert (s.st_dev, s.st_ino) == (link.stat().st_dev, link.stat().st_ino)
    devices = []

    def loop(path, offset, partscan=False):
        cmd = ['losetup', '--show', '--find', '--offset', str(offset * MiB), '--sizelimit', str(96 * MiB)]
        if partscan:
            cmd.append('--partscan')
        dev = sp.check_output(cmd + [str(path)], text=True, timeout=20).strip()
        if not re.fullmatch(r"/dev/loop[0-9]+", dev):
            raise RuntimeError(f"unexpected loop device: {dev}")
        devices.append(dev)
        verify(dev, offset, 96)
        return dev

    def verify(dev, offset, size):
        with open(dev, 'rb', buffering=0) as f:
            info = bytearray(232)
            fcntl.ioctl(f, 0x4c05, info, True)
        disk, inode, rdev, offs, limit = struct.unpack_from('=5Q', info)
        assert (disk, inode, rdev, offs, limit) == (s.st_dev, s.st_ino, 0, offset * MiB, 96 * MiB), dev
        assert int(sp.check_output(['blockdev', '--getsize64', dev], timeout=15)) == size * MiB
        print(f'{dev}: backing={disk}:{inode} kernel_loop_offset={offs} member_length={size * MiB}', flush=True)

    def checksum():
        with image.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    try:
        p = case in {'same-parent', 'partition'}
        if p:
            sp.run(['sfdisk', str(image)], input='label: dos\nlabel-id: 0x33af1971\nunit: sectors\n\nstart=16384,size=163840,type=83\n', text=True, check=True, timeout=20)
        a = loop(image, 0, p)
        if p:
            partition = a + 'p1'
            sp.run(['udevadm', 'settle'], check=True, timeout=30)
            verify(partition, 0, 80)
            assert pathlib.Path('/sys/class/block', pathlib.Path(partition).name, 'start').read_text().strip() == '16384'
        if case == 'partition':
            a, b = partition, loop(link, 80)
        elif case == 'same-parent':
            b = partition
        elif case == 'backing-file':
            b = str(link)
        else:
            b = loop(link, 96 if case == 'adjacent' else 24)
            assert a != b
        if case == 'reverse':
            a, b = b, a
        sp.run(['udevadm', 'settle'], check=True, timeout=30)
        before = checksum()
        options = ['--file-devices'] if case == 'backing-file' else []
        cmd = [cli, 'pool', 'create', 'range-admission', '--no-mount', '--zero', '--redundancy', 'replicated=2', *options, '--devices', a, b]
        result = sp.run(cmd, text=True, stdout=sp.PIPE, stderr=sp.STDOUT, timeout=80)
        print(result.stdout, end='')
        for dev in devices:
            sp.run(['blockdev', '--flushbufs', dev], check=True, timeout=20)
        after = checksum()
        print(f'{case} exit={result.returncode} sha256_before={before} sha256_after={after}', flush=True)
        if case == 'adjacent':
            assert result.returncode == 0 and before != after
            status = sp.check_output([cli, 'pool', 'status', 'range-admission', '--devices', a, b], text=True, stderr=sp.STDOUT, timeout=15)
            print(status, end='')
            assert 'exported' in status.lower()
        else:
            assert result.returncode != 0 and 'overlapping' in result.stdout.lower() and before == after
    finally:
        failed = []
        for dev in reversed(devices):
            if sp.run(['losetup', '--detach', dev], check=False, timeout=20).returncode:
                failed.append(dev)
        if failed:
            raise RuntimeError(f"failed to detach: {failed}")
        sp.run(['udevadm', 'settle'], check=True, timeout=30)
        assert not sp.check_output(['losetup', '-j', str(image)], text=True).strip()
    print(f'LOOP-CREATE-{case.upper()}-PASS', flush=True)


for case in ('overlap', 'reverse', 'adjacent', 'same-parent', 'partition', 'backing-file'):
    root = scratch / case
    root.mkdir(mode=0o700)
    check_case(root, case)
print('LOOP-CREATE-OVERLAP-PASS', flush=True)
