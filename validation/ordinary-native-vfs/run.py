#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import runpy
import shutil
import subprocess as sp
import sys
from pathlib import Path

src, cli, kernel, vfs, bb, work, evidence = map(Path, sys.argv[1:])
init = Path(__file__).with_name('init')
runtime = runpy.run_path(str(src / 'validation/power-cut/run.py'))['elf_runtime_paths']
tree = work / 'init'
for directory in ('bin', 'dev', 'proc', 'sys', 'work', 'run', 'mnt', 'child', 'native', 'etc'):
    (tree / directory).mkdir(parents=True, exist_ok=True)
for source, dest in [(cli, 'bin/tidefsctl'), (bb, 'bin/busybox'), (vfs, 'vfs.ko'), (init, 'init')]:
    shutil.copyfile(source, tree / dest)
    (tree / dest).chmod(0o755)
(tree / 'bin/sh').symlink_to('busybox')
sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
        src / 'validation/ordinary-native-vfs/check-root.c', '-o', tree / 'bin/check-root'], check=True)
for library in runtime(cli):
    target = tree / library.relative_to('/')
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(library, target)
    target.chmod(0o755)
archive = work / 'initrd.cpio'
with archive.open('xb') as f:
    names = ['./' + str(p.relative_to(tree)) for p in sorted(tree.rglob('*'))]
    sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=tree,
           input=('\0'.join(names) + '\0').encode(), stdout=f, check=True)
sp.run(['gzip', '-1', archive], check=True)
disk = work / 'scratch.raw'
with disk.open('xb') as f:
    f.truncate(96 << 20)
argv = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2', '-m', '768',
        '-no-user-config', '-nodefaults', '-display', 'none', '-nic', 'none', '-monitor', 'none',
        '-serial', 'stdio', '-no-reboot', '-kernel', kernel, '-initrd', work / 'initrd.cpio.gz',
        '-append', 'console=ttyS0 rdinit=/init loglevel=5 panic=-1 bdev_allow_write_mounted=0',
        '-drive', f'if=none,id=member,format=raw,file={disk},cache=none',
        '-device', 'virtio-blk-pci,drive=member,serial=tfs-m3-named-qa']
for phase in ('seed', 'native', 'reopen'):
    args = argv.copy()
    args[args.index('-append') + 1] += f' tidefs_phase={phase}'
    console = evidence / f'{phase}.console'
    with console.open('xb') as f:
        sp.run(args, stdin=sp.DEVNULL, stdout=f, stderr=sp.STDOUT, timeout=100, check=True)
    output = console.read_text(errors='replace')
    if phase == 'native':
        assert output.splitlines().count('M3:ordinary-native-root-authenticated') == 1, output[-6000:]
    assert output.splitlines().count(f'M3:ordinary-named-{phase}-verified') == 1, output[-6000:]
    assert output.splitlines().count('M3:exit=0') == 1, output[-6000:]
    assert not any(x in output for x in ('WARNING:', 'Kernel panic', 'BUG:', 'rcu: stall')), output[-6000:]
