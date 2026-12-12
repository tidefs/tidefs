#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Alternate native TideFS and OpenZFS durable file workloads in the same Linux guest configuration."""
import argparse
import hashlib
import os
from pathlib import Path
import re
import runpy
import shutil
import statistics
import subprocess as sp
import tempfile

HERE = Path(__file__).resolve().parent
COUNTERS = {'read_sectors': 2, 'write_sectors': 6, 'flushes': 15}


def stage(opts, dst, system_runtime, module, ordinary=False):
    runtime = runpy.run_path(str(HERE.parent / 'power-cut' / 'run.py'))['elf_runtime_paths']
    with tempfile.TemporaryDirectory(prefix='initrd-', dir=dst) as tmp:
        out = Path(tmp)
        for name in ('bin', 'dev', 'proc', 'sys', 'work', 'mnt', 'etc'):
            (out / name).mkdir()
        for src, name in ((opts.cli, 'bin/tidefsctl'), (opts.busybox, 'bin/busybox'),
                          (module, 'vfs.ko'), (opts.spl, 'spl.ko'), (opts.zfs, 'zfs.ko'),
                          (HERE / ('ordinary-init' if ordinary else 'init'), 'init')):
            shutil.copyfile(src, out / name)
            (out / name).chmod(0o755)
        (out / 'bin/sh').symlink_to('busybox')
        if not ordinary:
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                    HERE.parent / 'fuse-to-native' / 'canonical-mount.c', '-o',
                    out / 'bin' / 'canonical-mount'], check=True)
        (out / 'etc/mtab').symlink_to('/proc/self/mounts')
        libs = {p.relative_to('/'): p for p in runtime(opts.cli)}
        for name in ('zpool', 'zfs'):
            exe = opts.zfs_userspace / 'sbin' / name
            shutil.copyfile(exe, out / 'bin' / name)
            (out / 'bin' / name).chmod(0o755)
            for path in system_runtime(exe, opts.zfs_userspace):
                relative = path.relative_to(opts.zfs_userspace if path.is_relative_to(opts.zfs_userspace) else '/')
                if relative in libs and libs[relative] != path:
                    raise RuntimeError(f'conflicting runtime dependencies at {relative}')
                libs[relative] = path
        for relative, src in libs.items():
            target = out / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(src, target)
            target.chmod(0o755)
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
                HERE / ('ordinary-workload.c' if ordinary else 'workload.c'), '-o', out / 'bin' / 'workload'], check=True)
        with (dst / 'boot.cpio').open('xb') as archive:
            names = ['./' + str(p.relative_to(out)) for p in sorted(out.rglob('*'))]
            sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=out,
                   input=('\0'.join(names) + '\0').encode(), stdout=archive, check=True)
        sp.run(['gzip', '-1', dst / 'boot.cpio'], check=True)


def guest(opts, disk, phase):
    profile = phase.startswith('profile-') and phase.endswith('-cut')
    phase = phase.removeprefix('profile-')
    image = (opts.artifacts / '.profile-image' if profile else opts.artifacts) / 'boot.cpio.gz'
    block_policy = 'bdev_allow_write_mounted=0 ' if opts.ordinary else ''
    if opts.ordinary:
        span = ',offset=1048576,size=268435456' if phase.startswith('ordinary-') else ''
        drive = ['-blockdev', f'driver=file,node-name=media,filename={disk},cache.direct=on',
                 '-blockdev', f'driver=raw,node-name=member,file=media{span}']
    else:
        drive = ['-drive', f'if=none,id=member,format=raw,file={disk},cache=none']
    return ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2',
            '-m', '768', '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
            '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel,
            '-initrd', image,
            '-append', f'console=ttyS0 rdinit=/init loglevel=5 panic=-1 {block_policy}'
                          f'tidefs_nfw={phase} tidefs_nfw_drain={int(opts.drain)} '
                          f'tidefs_nfw_profile={int(profile)}',
            *drive, '-device', 'virtio-blk-pci,drive=member,serial=tidefs-nfw-scratch']


def lines(console):
    got = console.read_text(errors='replace').splitlines()
    if any(bad in line for line in got for bad in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall')):
        raise RuntimeError(f'kernel failure in {console}')
    return got


def sole(log, prefix):
    selected = [line.removeprefix(prefix) for line in log if line.startswith(prefix)]
    if len(selected) != 1:
        raise RuntimeError(f'expected exactly one {prefix}')
    return selected[0]


def disk_delta(log, prefix, start="before", end="after"):
    before, after = ([int(x) for x in sole(log, prefix + tag + ' ').split()]
                     for tag in (start, end))
    delta = {name: after[i] - before[i] for name, i in COUNTERS.items()}
    if any(v < 0 for v in delta.values()):
        raise RuntimeError('lower disk counters went backwards')
    return delta


def zero_failure(opts, cut_at_ack):
    disk = opts.artifacts / 'scratch.raw'
    with disk.open('xb') as image:
        image.truncate(40 * 1024 * 1024)
    sp.run(['mkfs.ext4', '-q', '-F', disk], check=True)
    cut = opts.artifacts / 'write.console'
    cut_at_ack(guest(opts, disk, 'zero-failure-cut'), cut, b'NFW:zero-refused-unlabeled',
               event_label=b'NFW-host: SIGKILL QEMU after refused creation')
    if lines(cut).count('NFW:zero-refused-unlabeled') != 1:
        raise RuntimeError('missing refusal before cut')
    recovery = opts.artifacts / 'recovery.console'
    with recovery.open('xb') as out:
        sp.run(guest(opts, disk, 'zero-failure-recover'), stdin=sp.DEVNULL, stdout=out,
               stderr=sp.STDOUT, timeout=100, check=True)
    got = lines(recovery)
    if got.count('NFW:cold-zero-refused-unlabeled') != 1 or got.count('NFW:exit=0') != 1:
        raise RuntimeError('cold partial member did not refuse')
    print('ENOSPC left an unlabeled file; cold pool status refused it')


def sample(opts, dst, arm, cut_at_ack):
    disk = dst / 'scratch.raw'
    with disk.open('xb') as image:
        image.truncate(128 * 1024 * 1024)
    sp.run(['mkfs.ext4', '-q', '-F', disk], check=True)
    cut = dst / 'write.console'
    marker = b'NFW:overwrite-drained' if opts.drain else b'NFW:overwrite-fsynced'
    cut_at_ack(guest(opts, disk, arm + '-cut'), cut, marker,
               event_label=b'NFW-host: SIGKILL QEMU after ' + marker.removeprefix(b'NFW:'))
    log = lines(cut)
    arm = arm.removeprefix('profile-')
    if any(line.startswith('NFW:exit=') for line in log):
        raise RuntimeError('guest exited instead of being cut')
    if log.count('NFW:prewritten-member-byte-identical') != (arm == 'prewritten'):
        raise RuntimeError(f'unexpected member preparation in {cut}')
    if log.count('NFW:zero-created-exclusive') != (arm == 'zero-create'):
        raise RuntimeError(f'unexpected zero-create receipt in {cut}')
    setup = None
    if arm != 'zfs':
        setup = (int(sole(log, 'NFW:setup-ns=')) / 1e6,
                 int(sole(log, 'NFW:member-sectors=')), disk_delta(log, 'NFW:lower-setup-'))
    prepare = None
    if log.count('NFW:prefix-member-byte-identical') != (arm == 'prefix'):
        raise RuntimeError(f'unexpected prefix preparation in {cut}')
    if arm == 'prefix':
        prepare = (int(sole(log, 'NFW:prepare-ns=')) / 1e6,
                   int(sole(log, 'NFW:prefix-sectors=')), disk_delta(log, 'NFW:lower-prepare-'))
    report = sole(log, 'NFW:elapsed-ns=')
    elapsed, p95, writes, total = map(int, re.fullmatch(r'(\d+) p95-ns=(\d+) writes=(\d+) bytes=(\d+)', report).groups())
    if (writes, total) != (96, 96 * 4032) or not 0 < p95 <= elapsed:
        raise RuntimeError('unexpected workload counters or duration')
    delta = disk_delta(log, 'NFW:lower-')
    drain = None
    if opts.drain:
        drain_ns, whole = map(int, re.fullmatch(r'(\d+) whole-ns=(\d+)', sole(log, 'NFW:drain-ns=')).groups())
        if not 0 < drain_ns <= whole - elapsed:
            raise RuntimeError('invalid combined workload and drain window')
        drain = (total * 1e9 / whole / 2**20, drain_ns / 1e6,
                 disk_delta(log, 'NFW:lower-', 'before', 'drained'))
    recovery = dst / 'recovery.console'
    with recovery.open('xb') as out:
        sp.run(guest(opts, disk, arm + '-recover'), stdin=sp.DEVNULL, stdout=out,
               stderr=sp.STDOUT, timeout=100, check=True)
    got = lines(recovery)
    if got.count('NFW:recovered-exact-bytes') != 1 or got.count('NFW:exit=0') != 1:
        raise RuntimeError(f'no cold recovery in {recovery}')
    return total * 1e9 / elapsed / 2**20, p95 / 1e6, delta, setup, prepare, drain


def ordinary_samples(opts, helpers):
    samples = {'ordinary': [], 'zfs': []}
    for i in range(1, 4):
        for arm in samples:
            dst = opts.artifacts / f'{i}-{arm}'
            dst.mkdir()
            disk = dst / 'scratch.raw'
            with disk.open('xb') as image:
                image.truncate(258 * 1024 * 1024)
            # Linux partitions and QEMU raw offsets present the same backing
            # byte range with no guest partition alias on the TideFS arm.
            if arm == 'zfs':
                sp.run(['sfdisk', '--quiet', disk], check=True,
                       input=b'label: dos\nunit: sectors\n\nstart=2048, size=524288, type=83\n')
            with (dst / 'seed.console').open('xb') as log:
                sp.run(guest(opts, disk, arm + '-seed'), stdin=sp.DEVNULL, stdout=log,
                       stderr=sp.STDOUT, timeout=100, check=True)
            seeded = lines(dst / 'seed.console')
            if seeded.count('NFW:seeded') != 1 or seeded.count('NFW:exit=0') != 1:
                raise RuntimeError(f'{arm} did not seed and export {disk}')
            cut = dst / 'write.console'
            helpers['cut_at_ack'](guest(opts, disk, arm + '-cut'), cut, b'NFW:overwrite-fdatasynced',
                                  event_label=b'NFW-host: SIGKILL QEMU after fdatasync')
            log = lines(cut)
            if any(line.startswith('NFW:exit=') for line in log):
                raise RuntimeError(f'{arm} exited instead of being cut')
            timing = re.fullmatch(r'(\d+) p95-ns=(\d+) writes=(\d+) bytes=(\d+)',
                                  sole(log, 'NFW:elapsed-ns='))
            if timing is None:
                raise RuntimeError(f'invalid timing record in {cut}')
            elapsed, p95, writes, total = map(int, timing.groups())
            if (writes, total) != (96, 96 * 512) or not 0 < p95 <= elapsed:
                raise RuntimeError(f'wrong work or duration in {cut}')
            recovered = dst / 'recovery.console'
            with recovered.open('xb') as out:
                sp.run(guest(opts, disk, arm + '-recover'), stdin=sp.DEVNULL, stdout=out,
                       stderr=sp.STDOUT, timeout=100, check=True)
            got = lines(recovered)
            if got.count('NFW:recovered-exact-bytes') != 1 or got.count('NFW:exit=0') != 1:
                raise RuntimeError(f'cold recovery failed in {recovered}')
            rate, tail = total * 1e9 / elapsed / 2**20, p95 / 1e6
            samples[arm].append((rate, tail))
            print(f'{i} {arm}: {rate:.4f} MiB/s, p95 {tail:.3f} ms, '
                  f'lower {disk_delta(log, "NFW:lower-")}; cold exact read passed', flush=True)
            disk.unlink()
    for arm, pairs in samples.items():
        for metric, series in zip(('MiB/s', 'p95 ms'), zip(*pairs)):
            mid = statistics.median(series)
            print(f'{arm}: median {mid:.4f} {metric}, spread {(max(series)-min(series))/mid:.2%}')
    save_digests(opts, sorted(opts.artifacts.glob('*/*.console')))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'kernel', 'busybox', 'vfs', 'spl', 'zfs', 'zfs_userspace', 'artifacts'):
        parser.add_argument(arg, type=lambda s: Path(s).resolve())
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument('--ordinary', action='store_true', help='test the ordinary named native mount against OpenZFS')
    modes.add_argument('--zero-create', action='store_true', help='compare --zero creation to OpenZFS')
    modes.add_argument('--zero-failure', action='store_true', help='cut after ENOSPC in zero initialization')
    modes.add_argument('--prewritten-control', action='store_true',
                        help='compare normal versus prewritten ext4 slots; diagnostic only')
    modes.add_argument('--prefix-control', action='store_true',
                        help='compare sparse and prefix-prepared TideFS to OpenZFS')
    parser.add_argument('--drain', action='store_true', help='include the final stable drain before the VM cut')
    parser.add_argument('--profile-vfs', type=lambda s: Path(s).resolve(),
                        help='add a diagnostic instrumented module to the three-arm prefix comparison')
    opts = parser.parse_args()
    if opts.profile_vfs and (not opts.prefix_control or opts.drain):
        parser.error('--profile-vfs requires --prefix-control without --drain')
    if opts.ordinary and opts.drain:
        parser.error('--ordinary times only acknowledged synchronous overwrites')
    if ',' in str(opts.artifacts):
        parser.error('QEMU disk path cannot contain a comma')
    os.umask(0o077)
    opts.artifacts.mkdir()
    helpers = runpy.run_path(str(HERE.parent / 'ublk-to-native' / 'run.py'))
    stage(opts, opts.artifacts, helpers['system_runtime'], opts.vfs, ordinary=opts.ordinary)
    if opts.ordinary:
        ordinary_samples(opts, helpers)
        return
    if opts.profile_vfs:
        profile = opts.artifacts / '.profile-image'
        profile.mkdir()
        stage(opts, profile, helpers['system_runtime'], opts.profile_vfs)
    if opts.zero_failure:
        zero_failure(opts, helpers['cut_at_ack'])
        save_digests(opts, sorted(opts.artifacts.glob('*.console')))
        return
    arms = ('tidefs', 'prewritten') if opts.prewritten_control else (
        ('tidefs', 'zero-create', 'zfs') if opts.zero_create else
        ('tidefs', 'prefix', 'zfs') if opts.prefix_control else ('tidefs', 'zfs'))
    if opts.profile_vfs:
        arms = ('tidefs', 'profile-tidefs', 'zfs', 'prefix', 'profile-prefix')
    samples = {arm: [] for arm in arms}
    drained = {arm: [] for arm in arms}
    for i in range(1, 4):
        start = (i - 1) * (2 if opts.profile_vfs else 1) if opts.prefix_control else 0
        order = arms[start:] + arms[:start]
        for arm in order:
            dst = opts.artifacts / f'{i}-{arm}'
            dst.mkdir()
            rate, tail, delta, setup, prepare, drain = sample(opts, dst, arm, helpers['cut_at_ack'])
            samples[arm].append((rate, tail))
            print(f'{i} {arm}: {rate:.4f} MiB/s, p95 {tail:.3f} ms, lower {delta}; cold recovery passed', flush=True)
            if setup:
                ms, sectors, io = setup
                print(f'{i} {arm}: create {ms:.3f} ms, allocated sectors {sectors}, lower {io}', flush=True)
            if prepare:
                ms, sectors, io = prepare
                print(f'{i} {arm}: prepare {ms:.3f} ms, allocated sectors {sectors}, lower {io}', flush=True)
            if drain:
                rate, ms, io = drain
                drained[arm].append((rate, ms))
                bill = (96 * 4032 / 2**20) / ((96 * 4032 / 2**20) / rate + (prepare[0] / 1e3 if prepare else 0))
                print(f'{i} {arm}: whole {rate:.4f} MiB/s, drain {ms:.3f} ms, lower {io}; '
                      f'whole plus preparation {bill:.4f} MiB/s', flush=True)
    for arm, pairs in samples.items():
        for metric, series in zip(('MiB/s', 'p95 ms'), zip(*pairs)):
            mid = statistics.median(series)
            print(f'{arm}: median {mid:.4f} {metric}, spread {(max(series)-min(series))/mid:.2%}')
        for metric, series in zip(('whole MiB/s', 'drain ms'), zip(*drained[arm])):
            mid = statistics.median(series)
            print(f'{arm}: median {mid:.4f} {metric}, spread {(max(series)-min(series))/mid:.2%}')
    save_digests(opts, sorted(opts.artifacts.glob('*/*.console')))


def save_digests(opts, consoles):
    inputs = [opts.cli, opts.kernel, opts.vfs, opts.spl, opts.zfs, opts.busybox,
              *consoles, opts.artifacts / 'boot.cpio.gz']
    if opts.profile_vfs:
        inputs.extend((opts.profile_vfs, opts.artifacts / '.profile-image' / 'boot.cpio.gz'))
    with (opts.artifacts / 'sha256.txt').open('x') as out:
        for path in inputs:
            with path.open('rb') as src:
                print(hashlib.file_digest(src, 'sha256').hexdigest(), path, file=out)


if __name__ == '__main__':
    main()
