#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify both directions of same-member ublk and native block handoff in disposable Linux."""
import argparse
import hashlib
import os
import re
from pathlib import Path
import runpy
import selectors
import signal
import statistics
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
        files = [(opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'),
                 (opts.module, 'block.ko'), (HERE / 'init', 'init')]
        if opts.ublk is not None:
            files.append((opts.ublk, 'ublk.ko'))
        for candidate, name in files:
            shutil.copyfile(candidate, out / name)
            (out / name).chmod(0o755)
        (out / 'bin/sh').symlink_to('busybox')
        for name in ('consumer', 'indexed', 'denywrite', 'damage', 'indexed-cost'):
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
    for name in ('cli', 'kernel', 'busybox', 'module'):
        p.add_argument(name, type=lambda s: Path(s).resolve())
    p.add_argument('ublk', type=lambda s: None if s == 'builtin' else Path(s).resolve(),
                   help="matching ublk module file, or 'builtin' for a kernel with BLK_DEV_UBLK=y")
    p.add_argument('artifacts', type=lambda s: Path(s).resolve())
    p.add_argument('--accel', choices=('kvm', 'tcg'), default='tcg')
    mode = p.add_mutually_exclusive_group()
    mode.add_argument('--measure-indexed', action='store_true', help='alternate three runs per indexed population')
    mode.add_argument('--profile', action='append', choices=('flat', 'indexed', 'native-rw', 'native-cut', 'native-indexed-cut', 'native-indexed-corrupt'))
    opts = p.parse_args()
    dst = opts.artifacts
    if ',' in str(dst):
        p.error('QEMU disk path cannot contain a comma')
    os.umask(0o077)
    dst.mkdir(mode=0o700)
    stage(opts, dst)
    opts.boot_image = dst / 'boot.cpio.gz'
    if opts.measure_indexed:
        measure_indexed(opts, dst)
        return
    for profile in opts.profile or ('flat', 'indexed', 'native-rw', 'native-cut'):
        exercise(opts, dst, profile)


def measure_indexed(opts, dst):
    data = {'small': [], 'large': []}
    for trial in range(1, 4):
        # Alternate populations, starting each measurement from fresh media.
        for size in ('small', 'large'):
            out = dst / f'{trial}-{size}'
            out.mkdir()
            profile = f'cost-{size}-cut'
            exercise(opts, out, profile)
            log = (out / f'{profile}.console').read_text()
            m = re.findall(r'^M3B:write-cost seeds=(\d+) operations=48 elapsed_ns=(\d+) p95_ns=(\d+)$',
                           log, re.M)
            seeds = 80 if size == 'small' else 240
            if len(m) != 1 or int(m[0][0]) != seeds:
                raise SystemExit(f'bad measurement in {out}')
            _, ns, p95 = map(int, m[0])
            data[size].append((48 * 4096 * 1e9 / (ns * 2**20), p95 / 1e6))
    for size, trials in data.items():
        throughput, tail = map(statistics.median, zip(*trials))
        print(f'{size}: median {throughput:.4f} MiB/s, p95 {tail:.3f} ms, trials {trials}')


def exercise(opts, dst, profile):
    disk = dst / f'{profile}.raw'
    with disk.open('xb') as image:
        image.truncate((96 if profile.startswith('cost-') else 64) * 1024 * 1024)
    sp.run(['mkfs.ext4', '-q', '-F', disk], check=True)
    boot(opts, dst, disk, profile)
    if profile == 'native-cut':
        boot(opts, dst, disk, 'ublk-recovery')
    if profile == 'native-indexed-cut':
        boot(opts, dst, disk, 'indexed-recovery')
    if profile.startswith('cost-'):
        boot(opts, dst, disk, profile.removesuffix('cut') + 'recovery')


def boot(opts, dst, disk, profile):
    console = dst / f'{profile}.console'
    start = time.monotonic()
    argv = ['qemu-system-x86_64', '-machine', f'q35,accel={opts.accel}',
            '-cpu', 'host' if opts.accel == 'kvm' else 'max', '-smp', '2', '-m', '768',
            '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
            '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel,
            '-initrd', opts.boot_image, '-append', f'console=ttyS0 rdinit=/init loglevel=5 panic=-1 tidefs_m3b={profile}',
            '-drive', f'if=none,id=member,format=raw,file={disk},cache=none',
            '-device', 'virtio-blk-pci,drive=member,serial=tidefs-m3b-test']
    if profile.endswith('-cut'):
        cut_at_ack(argv, console)
    else:
        with console.open('xb') as log:
            sp.run(argv, stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT, timeout=100, check=True)
    lines = console.read_text(errors='replace').splitlines()
    markers = ['M3B:ublk-flushed-verified-detached', 'M3B:stale-digest-refused', 'M3B:active-writer-refused',
               'M3B:native-read-exact-bytes-and-holes', 'M3B:released-native-inode-pin', 'M3B:exit=0']
    if profile == 'native-rw':
        markers = ['M3B:native-writer-excludes-alternate-name', 'M3B:native-write-flush-acked',
                   'M3B:ublk-reopened-native-write', 'M3B:exit=0']
    if profile.endswith('-cut'):
        markers = ['M3B:native-writer-excludes-alternate-name', 'M3B:native-write-flush-acked',
                   'M3B-host: SIGKILL QEMU after block flush']
        if any(line.startswith('M3B:exit=') for line in lines):
            raise SystemExit(f'native writer exited before cut; see {console}')
    if profile == 'native-indexed-corrupt':
        markers = ['M3B:ublk-seeded-indexed-volume', 'M3B:native-writer-excludes-alternate-name',
                   'M3B:native-rejected-retained-corruption-before-publication', 'M3B:exit=0']
    if profile == 'native-indexed-cut':
        markers.append('M3B:ublk-seeded-indexed-volume')
    if profile in ('ublk-recovery', 'indexed-recovery'):
        markers = ['M3B:ublk-recovered-native-write-after-cut', 'M3B:exit=0']
    if profile.startswith('cost-') and profile.endswith('-recovery'):
        seeds = 80 if profile.startswith('cost-small-') else 240
        markers = ['M3B:ublk-recovered-native-write-after-cut', 'M3B:exit=0',
                   f'M3B:write-cost-exact seeds={seeds} blocks=2048']
    if profile == 'indexed':
        markers.append('M3B:reachable-indexed-data-corruption-refused')
    markers.append('M3B:ublk-driver=' + ('module' if opts.ublk is not None else 'builtin'))
    if (any(lines.count(m) != 1 for m in markers) or
            any(any(bad in line for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall'))
                for line in lines)):
        raise SystemExit(f'native handoff did not pass; see {console}')
    print(f'{profile}: fixture boot through stop: {time.monotonic() - start:.3f}s')
    for line in lines:
        if line.startswith('M3B:') or line.startswith('M3B-host:'):
            print(line)
    with (dst / f'{profile}.sha256.txt').open('x') as out:
        inputs = [opts.cli, opts.kernel, opts.module, console]
        if opts.ublk is not None:
            inputs.append(opts.ublk)
        for image in inputs:
            with image.open('rb') as src:
                print(hashlib.file_digest(src, 'sha256').hexdigest(), image, file=out)


def cut_at_ack(argv, console):
    marker = b'M3B:native-write-flush-acked'
    with sp.Popen(argv, stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=sp.STDOUT) as vm, \
            console.open('xb') as log, selectors.DefaultSelector() as poll:
        poll.register(vm.stdout, selectors.EVENT_READ)
        deadline = time.monotonic() + 100
        pending = b''
        try:
            while (remaining := deadline - time.monotonic()) > 0 and poll.select(remaining):
                chunk = os.read(vm.stdout.fileno(), 65536)
                if not chunk:
                    break
                log.write(chunk)
                *lines, pending = (pending + chunk).split(b'\n')
                if marker in [line.rstrip(b'\r') for line in lines]:
                    vm.kill()
                    if vm.wait(timeout=5) != -signal.SIGKILL:
                        break
                    log.write(b'M3B-host: SIGKILL QEMU after block flush\n')
                    return
            raise SystemExit(f'no guest flush acknowledgment before whole-VM cut; see {console}')
        finally:
            if vm.poll() is None:
                vm.kill()
                vm.wait(timeout=5)


if __name__ == '__main__':
    main()
