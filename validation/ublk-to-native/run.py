#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify same-member ublk-to-native read-only handoff in disposable Linux."""
import argparse
import hashlib
import os
from pathlib import Path
import runpy
import shutil
import subprocess as sp
import tempfile
import time

HERE = Path(__file__).resolve().parent


def stage(opts, dst):
    runtime = runpy.run_path(str(HERE.parent / 'power-cut' / 'run.py'))['elf_runtime_paths']
    with tempfile.TemporaryDirectory(prefix='initrd-', dir=dst) as tmp:
        out = Path(tmp)
        for name in ('bin', 'dev', 'proc', 'sys', 'work', 'etc'):
            (out / name).mkdir()
        for candidate, name in [(opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'),
                                (opts.module, 'block.ko'), (opts.ublk, 'ublk.ko'), (HERE / 'init', 'init')]:
            shutil.copyfile(candidate, out / name)
            (out / name).chmod(0o755)
        (out / 'bin/sh').symlink_to('busybox')
        for name in ('consumer', 'indexed', 'denywrite', 'damage'):
            source = HERE / (name + '.c') if name != 'consumer' else HERE.parent / 'power-cut' / 'consumer.c'
            sp.run(['cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-static',
                    source, '-o', out / 'bin' / name], check=True)
        for source in runtime(opts.cli):
            lib = out / source.relative_to('/')
            lib.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, lib)
            lib.chmod(0o755)
        with (dst / 'boot.cpio').open('xb') as archive:
            names = ['./' + str(p.relative_to(out)) for p in sorted(out.rglob('*'))]
            sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=out,
                   input=('\0'.join(names) + '\0').encode(), stdout=archive, check=True)
        sp.run(['gzip', '-1', dst / 'boot.cpio'], check=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('cli', 'kernel', 'busybox', 'module', 'ublk', 'artifacts'):
        p.add_argument(name, type=lambda s: Path(s).resolve())
    p.add_argument('--accel', choices=('kvm', 'tcg'), default='tcg')
    opts = p.parse_args()
    dst = opts.artifacts
    if ',' in str(dst):
        p.error('QEMU disk path cannot contain a comma')
    os.umask(0o077)
    dst.mkdir(mode=0o700)
    stage(opts, dst)
    for profile in ('flat', 'indexed'):
        exercise(opts, dst, profile)


def exercise(opts, dst, profile):
    disk = dst / f'{profile}.raw'
    with disk.open('xb') as image:
        image.truncate(64 * 1024 * 1024)
    sp.run(['mkfs.ext4', '-q', '-F', disk], check=True)
    console = dst / f'{profile}.console'
    start = time.monotonic()
    argv = ['qemu-system-x86_64', '-machine', f'q35,accel={opts.accel}',
            '-cpu', 'host' if opts.accel == 'kvm' else 'max', '-smp', '2', '-m', '768',
            '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
            '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel,
            '-initrd', dst / 'boot.cpio.gz', '-append', f'console=ttyS0 rdinit=/init loglevel=5 panic=-1 tidefs_m3b={profile}',
            '-drive', f'if=none,id=member,format=raw,file={disk},cache=none',
            '-device', 'virtio-blk-pci,drive=member,serial=tidefs-m3b-test']
    with console.open('xb') as log:
        sp.run(argv, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, timeout=100, check=True)
    lines = console.read_text(errors='replace').splitlines()
    markers = ['M3B:ublk-flushed-verified-detached', 'M3B:stale-digest-refused', 'M3B:active-writer-refused',
               'M3B:native-read-exact-bytes-and-holes', 'M3B:released-native-inode-pin', 'M3B:exit=0']
    if profile == 'indexed':
        markers.append('M3B:reachable-indexed-data-corruption-refused')
    if (any(lines.count(m) != 1 for m in markers) or
            any(any(bad in line for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall'))
                for line in lines)):
        raise SystemExit(f'native handoff did not pass; see {console}')
    print(f'{profile}: fixture boot through shutdown: {time.monotonic() - start:.3f}s')
    for line in lines:
        if line.startswith('M3B:'):
            print(line)
    with (dst / f'{profile}.sha256.txt').open('x') as out:
        for image in (opts.cli, opts.kernel, opts.module, opts.ublk, console):
            with image.open('rb') as src:
                print(hashlib.file_digest(src, 'sha256').hexdigest(), image, file=out)


if __name__ == '__main__':
    main()
