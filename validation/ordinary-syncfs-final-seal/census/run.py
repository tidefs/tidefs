#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare ordinary application syncfs on one disposable raw virtio member."""
import argparse
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess as sp
from pathlib import Path

from elf import elf_runtime_paths
from census import check_census
from spending import check_spending

HERE = Path(__file__).resolve().parent



def checked(*argv, **kw):
    return sp.run(argv, check=True, **kw)


def image_hash(path):
    with path.open('rb') as binary:
        return hashlib.file_digest(binary, 'sha256').hexdigest()


def make_initrd(opts):
    root = opts.artifacts / 'initrd'
    for sub in ('bin', 'dev', 'etc', 'mnt', 'modules', 'proc', 'run', 'sys', 'tmp'):
        (root / sub).mkdir(parents=True)

    def install(src, dst):
        target = root / str(dst).lstrip('/')
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, target)
        target.chmod(0o755)

    def binary(src, name):
        install(src, 'bin/' + name)
        for lib in elf_runtime_paths(src):
            install(lib, lib)

    assert not elf_runtime_paths(opts.busybox), 'requires static BusyBox'
    install(HERE / 'init', 'init')
    install(opts.busybox, 'bin/busybox')
    for applet in ('mount', 'umount', 'sh'):
        (root / 'bin' / applet).symlink_to('busybox')
    binary(opts.cli, 'tidefsctl')
    for name in ('workload', 'stamp'):
        checked('cc', '-static', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', HERE / f'{name}.c', '-o', root / 'bin' / name)
    checked('cc', '-shared', '-fPIC', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', HERE / 'observer.c', '-o', root / 'fault.so', '-ldl')
    archive = opts.artifacts / 'root.cpio'
    with archive.open('xb') as out:
        checked('cpio', '--null', '--quiet', '-o', '-H', 'newc', cwd=root, stdout=out,
                input=b''.join(os.fsencode(str(p.relative_to(root))) + b'\0' for p in sorted(root.rglob('*'))))
    checked('gzip', '-1', archive)
    return archive.with_suffix('.cpio.gz')


def boot(opts, archive, disk, log, arm, phase, trace):
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2', '-m', '2048',
            '-nodefaults', '-no-user-config', '-no-reboot', '-display', 'none', '-nic', 'none', '-monitor', 'none',
            '-serial', 'stdio', '-kernel', opts.kernel, '-initrd', archive, '-append',
            f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 bench_arm={arm} bench_phase={phase} bench_trace={int(trace)}',
            '-drive', f'if=none,id=member,file={disk},format=raw,cache=none,werror=report', '-device', 'virtio-blk-pci,drive=member']
    with log.open('xb') as out:
        checked(*args, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, timeout=165)
    text = log.read_text(errors='replace')
    if 'BENCH-OK' not in text.splitlines() or 'BENCH-FAIL' in text or 'Kernel panic' in text:
        raise RuntimeError(f'{log}:\n{text[-10000:]}')
    return text


def device_counts(text):
    before, after = [list(map(int, row.split())) for row in
                     re.findall(r'^BENCH-IO-(?:before|after) +([ 0-9]+)$', text, re.M)]
    assert len(before) == len(after) == 17 and all(after[i] >= before[i] for i in (2, 6, 15))
    return dict(read_sectors=after[2] - before[2], write_sectors=after[6] - before[6],
                flushes=after[15] - before[15])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for k in ('cli', 'kernel', 'busybox', 'artifacts'):
        parser.add_argument(k, type=Path)
    parser.add_argument('--arm', choices=('plain', 'cached'), action='append', required=True)
    opts = parser.parse_args()
    assert len(set(opts.arm)) == len(opts.arm)
    assert os.geteuid() == 0 and Path('/dev/kvm').is_char_device()
    opts.artifacts.mkdir(mode=0o700)
    print(json.dumps({f'{label}_sha256': image_hash(getattr(opts, label)) for label in ('cli', 'kernel', 'busybox')}), flush=True)
    archive = make_initrd(opts)
    print(json.dumps({'initrd_sha256': image_hash(archive)}), flush=True)
    for arm in opts.arm:
        disk = opts.artifacts / f'{arm}.member'
        with disk.open('xb') as f:
            os.posix_fallocate(f.fileno(), 0, 2 << 30)
            part = struct.pack('<B3sB3sII', 0, b'\0'*3, 0x83, b'\0'*3, 2048, 4190208)
            f.write(bytes(446) + part + bytes(48) + b'\x55\xaa')
            f.flush()
            os.fsync(f.fileno())
        live = boot(opts, archive, disk, disk.with_suffix('.run'), arm, 'run', True)
        cold = boot(opts, archive, disk, disk.with_suffix('.cold'), arm, 'cold', False)
        assert 'BENCH-EXACT' in cold.splitlines()
        assert re.findall('^BENCH-INODE (.+)$', cold, re.M) == re.findall('^BENCH-INODE (.+)$', live, re.M)
        assert re.search(r'"pass"\s*:\s*true', cold), cold[-8000:]
        print(json.dumps(dict(arm=arm, verified=True, scrub=True, device=device_counts(live)) |
                         check_census(live) | dict(spending=check_spending(live))), flush=True)
        disk.unlink()



if __name__ == '__main__':
    main()
