#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify a canonical native handoff and bounded overwrite in disposable Linux."""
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
        for name in ('bin', 'dev', 'proc', 'sys', 'work', 'mnt', 'native', 'etc'):
            (out / name).mkdir()
        for candidate, name in [(opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'),
                                (opts.module, 'vfs.ko'), (HERE / 'init', 'init')]:
            shutil.copyfile(candidate, out / name)
            (out / name).chmod(0o755)
        (out / 'bin/sh').symlink_to('busybox')
        sp.run(['cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-static',
                HERE / 'corrupt.c', '-o', out / 'bin' / 'corrupt'], check=True)
        if opts.native_overwrite:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE / 'overwrite.c', '-o', out / 'bin' / 'overwrite'], check=True)
        if opts.neighbor_ublk is not None:
            (out / 'neighbor-ublk').touch()
            if opts.neighbor_ublk != 'builtin':
                shutil.copyfile(opts.neighbor_ublk, out / 'ublk.ko')
            for name in ('indexed', 'damage'):
                sp.run(['cc', '-std=c11', '-O2', '-Wextra', '-Werror', '-static',
                        HERE.parent / 'ublk-to-native' / (name + '.c'), '-o', out / 'bin' / name], check=True)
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
    for name in ('cli', 'kernel', 'busybox', 'module', 'artifacts'):
        p.add_argument(name, type=lambda s: Path(s).resolve())
    p.add_argument('--accel', choices=('kvm', 'tcg'), default='tcg')
    p.add_argument('--neighbor-ublk', type=lambda s: s if s == 'builtin' else Path(s).resolve(),
                   help="exercise a populated indexed neighbor using the given ublk module or 'builtin'")
    p.add_argument('--native-overwrite', action='store_true',
                   help='cut the VM after an acknowledged native overwrite and reopen via FUSE')
    opts = p.parse_args()
    if opts.native_overwrite and opts.neighbor_ublk is None:
        p.error('--native-overwrite also requires --neighbor-ublk')
    dst = opts.artifacts
    if ',' in str(dst):
        p.error('QEMU disk path cannot contain a comma')
    os.umask(0o077)
    dst.mkdir(mode=0o700)
    stage(opts, dst)
    disk = dst / 'scratch.raw'
    with disk.open('xb') as image:
        image.truncate(64 * 1024 * 1024)
    sp.run(['mkfs.ext4', '-q', '-F', disk], check=True)
    console = dst / 'console'
    start = time.monotonic()
    argv = ['qemu-system-x86_64', '-machine', f'q35,accel={opts.accel}',
            '-cpu', 'host' if opts.accel == 'kvm' else 'max', '-smp', '2', '-m', '768',
            '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
            '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel,
            '-initrd', dst / 'boot.cpio.gz', '-append', 'console=ttyS0 rdinit=/init loglevel=5 panic=-1',
            '-drive', f'if=none,id=member,format=raw,file={disk},cache=none',
            '-device', 'virtio-blk-pci,drive=member,serial=tidefs-m3-scratch']
    if opts.native_overwrite:
        command_line = argv.index('-append') + 1
        argv[command_line] += ' tidefs_native=overwrite'
        cut_at_ack = runpy.run_path(str(HERE.parent / 'ublk-to-native' / 'run.py'))['cut_at_ack']
        cut_at_ack(argv, dst / 'write-cut.console', b'M3:native-overwrite-fsynced',
                   event_label=b'M3-host: SIGKILL QEMU after native file fsync')
        cut = (dst / 'write-cut.console').read_text(errors='replace')
        for marker in ('M3:native-writer-excludes-hard-link-open', 'M3:native-overwrite-fsynced'):
            if cut.splitlines().count(marker) != 1:
                raise SystemExit(f'native overwrite missing {marker}')
        if any(bad in cut for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall', 'M3:exit=')):
            raise SystemExit('kernel failure or clean exit instead of an abrupt cut')
        argv[command_line] = argv[command_line].replace('=overwrite', '=recover')
    with console.open('xb') as log:
        sp.run(argv, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, timeout=100, check=True)
    lines = console.read_text(errors='replace').splitlines()
    markers = ('M3:stale-digest-refused', 'M3:absent-dataset-refused', 'M3:active-writer-refused',
               'M3:native-reopened-with-hard-link-and-immutable-backing',
               'M3:unselected-reachable-corruption-refused', 'M3:reachable-corruption-refused', 'M3:exit=0')
    markers += ('M3:created-neighbor-volume',)
    if opts.neighbor_ublk is not None:
        markers += ('M3:ublk-indexed-neighbor-verified', 'M3:unselected-volume-corruption-refused')
    if opts.native_overwrite:
        markers = ('M3:fuse-recovered-native-overwrite-and-hard-link', 'M3:exit=0')
    if (any(lines.count(m) != 1 for m in markers) or
            any(any(bad in line for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall'))
                for line in lines)):
        raise SystemExit(f'native handoff did not pass; see {console}')
    for line in lines:
        if line.startswith('M3:'):
            print(line)
    print(f'fixture boot through shutdown: {time.monotonic() - start:.3f}s')
    with (dst / 'sha256.txt').open('x') as out:
        inputs = [opts.cli, opts.kernel, opts.module, console]
        if opts.native_overwrite:
            inputs.append(dst / 'write-cut.console')
        if isinstance(opts.neighbor_ublk, Path):
            inputs.append(opts.neighbor_ublk)
        for image in inputs:
            with image.open('rb') as src:
                print(hashlib.file_digest(src, 'sha256').hexdigest(), image, file=out)


if __name__ == '__main__':
    main()
