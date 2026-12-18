#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare read-only FUSE and native VFS from the same exported singleton."""

import argparse
import hashlib
import json
from pathlib import Path
import random
import runpy
import shutil
import statistics
import subprocess as sp


def initramfs(src, cli, module, busybox, work):
    runtime = runpy.run_path(str(src / 'validation/power-cut/run.py'))['elf_runtime_paths']
    data = runpy.run_path(str(src / 'validation/owner-cache-scan/run.py'))['data']
    directory = work / 'initramfs'
    here = Path(__file__).parent
    for name in ('bin', 'dev', 'etc', 'proc', 'sys', 'run', 'mnt'):
        (directory / name).mkdir(parents=True, exist_ok=True)
    files = [(here / 'init', 'init'), (here / 'probe.c', 'probe.c'),
             (cli, 'bin/tidefsctl'), (busybox, 'bin/busybox'), (module, 'vfs.ko')]
    for path in runtime(cli):
        files.append((path, path.relative_to('/')))
    for source, dest in files:
        path = directory / dest
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, path)
        path.chmod(0o755)
    (directory / 'bin/sh').symlink_to('busybox')
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            directory / 'probe.c', '-o', directory / 'bin/probe'], check=True, timeout=30)
    (directory / 'probe.c').unlink()
    with (directory / 'fixture').open('xb') as f:
        for i in range(32):
            f.write(data(i))
    names = ['./' + str(p.relative_to(directory)) for p in sorted(directory.rglob('*'))]
    archive = work / 'initrd.cpio'
    with archive.open('xb') as out:
        sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=directory,
               input=('\0'.join(names) + '\0').encode(), stdout=out, check=True, timeout=30)
    sp.run(['gzip', '-1', archive], check=True, timeout=30)
    return archive.with_suffix('.cpio.gz')


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def cpu():
    return list(map(int, Path('/proc/stat').read_text().splitlines()[0].split()[1:9]))


def boot(arm, trial, order, kernel, archive, disk, work):
    log = work / f'{trial}-{arm}.console'
    args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2',
            '-m', '768', '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none',
            '-monitor', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', kernel,
            '-initrd', archive, '-append', f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 '
            f'bdev_allow_write_mounted=0 tidefs_arm={arm} tidefs_order={order}',
            '-drive', f'if=none,id=member,format=raw,file={disk},cache=none,werror=report',
            '-device', 'virtio-blk-pci,drive=member,serial=tfs-fixed-ro-qa']
    before = cpu()
    with log.open('xb') as out:
        sp.run(args, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, check=True,
               timeout=240 if arm.startswith('seed') else 100)
    after = cpu()
    lines = log.read_text(errors='replace').splitlines()
    assert [line for line in lines if line.startswith('END ')] == ['END 0'], log
    assert not any(term in line for term in ('WARNING:', 'Kernel panic', 'BUG:', 'Oops:', 'rcu: stall')
                   for line in lines), log
    return lines, after[-1] - before[-1], sum(after) - sum(before)


def extract(lines, prefix):
    [value] = [line.removeprefix(prefix) for line in lines if line.startswith(prefix)]
    return value


def counts(lines, phase):
    begin = lines.index(f'STATUS {phase}') + 1
    cache = json.loads('\n'.join(lines[begin:lines.index('STATUS-END', begin)]))
    assert cache['mounted_cache_host_admission'] == 'reserved', cache
    info = cache['mounted_read_cache']
    assert info['sampling'] == dict(sampled_mounts=1, unavailable_mounts=0, busy_mounts=0,
                                    retired_activity_complete=True), info
    return {key: info['activity'][key] for key in ('hits', 'misses', 'fills', 'hit_bytes')}


def member_reads(lines, phase, start='before', end='after'):
    before, after = (int(extract(lines, f'MEMBER {phase} {point} ').split()[2])
                     for point in (start, end))
    assert after >= before
    return after - before


def result(lines, arm):
    mount = [line for line in lines if ' /mnt ' in line and ' - ' in line]
    [mount] = mount
    header, types = mount.split(' - ', 1)
    assert 'ro' in header.split()[5].split(','), mount
    assert types.split()[0].split('.')[0] == ('tidefs' if arm == 'native' else 'fuse'), mount
    results = dict(mount_ns=int(extract(lines, f'MOUNT {arm} ')),
                   mount_read_sectors=member_reads(lines, 'mount'))
    if arm == 'native':
        import_ns, filesystem_mount_ns = map(int, extract(lines, 'NATIVE-STARTUP ').split())
        assert min(import_ns, filesystem_mount_ns) > 0
        assert import_ns + filesystem_mount_ns <= results['mount_ns']
        import_sectors = member_reads(lines, 'mount', end='imported')
        filesystem_mount_sectors = member_reads(lines, 'mount', start='imported')
        assert import_sectors + filesystem_mount_sectors == results['mount_read_sectors']
        results['native_startup'] = dict(import_ns=import_ns, filesystem_mount_ns=filesystem_mount_ns,
                                         import_read_sectors=import_sectors,
                                         filesystem_mount_read_sectors=filesystem_mount_sectors)
    for mode, expected in (('cold', 32), ('warm', 128)):
        total, *samples = map(int, extract(lines, f'PROBE {mode} ').split())
        assert len(samples) == expected and 0 < sum(samples) <= total
        before, after = (list(map(int, extract(lines, f"PHASE {mode} {end} ").split()[1:9]))
                         for end in ('before', 'after'))
        ticks = [y - x for x, y in zip(before, after, strict=True)]
        assert len(ticks) == 8 and min(ticks) >= 0
        sectors = member_reads(lines, mode)
        if mode == 'warm':
            assert sectors == 0, (arm, sectors)
        times = sorted(samples)
        results[mode] = dict(elapsed_ns=total, reads=expected, p50_ns=statistics.median(times),
                             p95_ns=times[(95 * expected - 1) // 100], read_ns=samples,
                             guest_cpu_ticks=sum(ticks), guest_steal_ticks=ticks[-1],
                             member_read_sectors=sectors)
    files = [tuple(map(int, ln.split()[1:])) for ln in lines if ln.startswith('FILE ')]
    assert files[:32] == files[32:] and [row[0] for row in files[:32]] == list(range(32)), files
    assert len({row[1] for row in files[:32]}) == 32, files
    if arm == 'fuse':
        for mode in ('cold', 'warm'):
            before, after = (counts(lines, f'{mode}-{end}') for end in ('before', 'after'))
            delta = {k: after[k] - before[k] for k in before}
            assert all(d >= 0 for d in delta.values()), delta
            assert (delta['misses'] > 0) if mode == 'cold' else (not any(delta.values())), delta
            results[mode]['owner_payload'] = delta
    return results, files[:32]


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('source', 'cli', 'kernel', 'module', 'busybox', 'work'):
        p.add_argument(name, type=Path)
    p.add_argument('--pairs', type=int, choices=(1, 8), default=1)
    p.add_argument('--native-first', action='store_true')
    p.add_argument('--check-acl-refusal', action='store_true')
    a = p.parse_args()
    src, cli, kernel, module, busybox, work = (getattr(a, name).resolve(strict=True)
        for name in ('source', 'cli', 'kernel', 'module', 'busybox', 'work'))
    assert not any(work.iterdir())
    archive = initramfs(src, cli, module, busybox, work)
    if a.check_acl_refusal:
        acl_disk = work / 'acl.raw'
        with acl_disk.open('xb') as f:
            f.truncate(256 << 20)
        boot('seed-acl', 0, '', kernel, archive, acl_disk, work)
        acl_digest = digest(acl_disk)
        for arm in ('fuse-acl', 'native-acl'):
            boot(arm, 0, '', kernel, archive, acl_disk, work)
            assert digest(acl_disk) == acl_digest, arm
        print(json.dumps(dict(acl_seed_sha256=acl_digest, fuse_named_acl_verified=True,
                              native_acl_mount_refused=True)), flush=True)
    disk = work / 'singleton.raw'
    with disk.open('xb') as f:
        f.truncate(256 << 20)
    boot('seed', 0, '0123456789abcdefghijklmnopqrstuv', kernel, archive, disk, work)
    sealed = digest(disk)
    print(json.dumps(dict(seed_sha256=sealed, cli_sha256=digest(cli), kernel_sha256=digest(kernel),
                          module_sha256=digest(module), initramfs_sha256=digest(archive))), flush=True)
    for trial in range(a.pairs):
        order = list('0123456789abcdefghijklmnopqrstuv')
        random.Random(trial).shuffle(order)
        arms = ('fuse', 'native')
        if bool(trial % 2) != a.native_first:
            arms = arms[::-1]
        entries = []
        for arm in arms:
            lines, steal, ticks = boot(arm, trial, ''.join(order), kernel, archive, disk, work)
            row, files = result(lines, arm)
            assert digest(disk) == sealed, ('read-only carrier changed exported member', arm)
            entries.append(files)
            print(json.dumps(dict(trial=trial, carrier=arm, outer_steal_ticks=steal,
                                  outer_cpu_ticks=ticks, **row)), flush=True)
        assert entries[0] == entries[1], entries
        print(json.dumps(dict(trial=trial, matching_visible_inodes=32)), flush=True)


if __name__ == '__main__':
    main()
