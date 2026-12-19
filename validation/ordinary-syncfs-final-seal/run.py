#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import importlib.util
import os
import re
import shutil
import subprocess as sp
import time
from pathlib import Path


here = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description="Check recovery after an ordinary FUSE syncfs final-barrier failure")
for argument in ('cli', 'kernel', 'busybox', 'artifacts'):
    parser.add_argument(argument, type=Path)
parser.add_argument('--device-observer', action='store_true',
                    help='observe the installed daemon FUSE headers instead of kernel tracepoints')
parser.add_argument('--nonforwarding-kernel', type=Path,
                    help='also require a zero syscall result without opcode 50 on this control kernel')
opts = parser.parse_args()
if opts.nonforwarding_kernel and not opts.device_observer:
    parser.error('--nonforwarding-kernel requires --device-observer')
cli, kernel, busybox = (p.resolve(strict=True) for p in (opts.cli, opts.kernel, opts.busybox))
assert Path('/dev/kvm').is_char_device(), 'requires KVM'
spec = importlib.util.spec_from_file_location('power', here.parent / 'power-cut/run.py')
power = importlib.util.module_from_spec(spec)
spec.loader.exec_module(power)
assert not power.elf_runtime_paths(busybox), 'requires static BusyBox'
D = opts.artifacts.resolve()
D.mkdir(mode=0o700)
print('CLI SHA-256:', hashlib.sha256(cli.read_bytes()).hexdigest(), flush=True)
root = D / 'root'; root.mkdir()
for folder in ('bin','mnt','dev','tmp','sys','proc','case','run'):
    (root / folder).mkdir()
def cmd(*args, **kwargs):
    return sp.run(args, check=True, **kwargs)
for src, dst in [(here / 'init', 'init'), (busybox, 'bin/busybox'), (cli, 'bin/tidefsctl')]:
    shutil.copyfile(src, root / dst); (root / dst).chmod(0o755)
for src in power.elf_runtime_paths(cli):
    dst = root / str(src).lstrip('/'); dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst); dst.chmod(0o755)
cmd('cc','-static','-std=c11','-O2','-Wall','-Wextra','-Werror', here / 'check.c','-o', root / 'bin/check')
cmd('cc','-shared','-fPIC','-std=c11','-O2','-Wall','-Wextra','-Werror', here / 'fault.c','-o', root / 'fault.so','-ldl')

symbols = sp.check_output(['nm', '-nSC', cli], text=True, timeout=20)
functions = [line.split()[:2] for line in symbols.splitlines()
             if line.endswith(' tidefs_local_object_store::pool::Pool::try_reuse_scoped_file_barrier')]
assert len(functions) == 1, functions
(root / 'reuse-pc').write_text(':'.join(functions[0]) + '\n')
with (D / 'boot.cpio').open('xb') as archive:
    cmd('cpio','--null','--quiet','-o','-H','newc',cwd=root,stdout=archive,
        input=b''.join(os.fsencode(str(p.relative_to(root)))+b'\0' for p in sorted(root.rglob('*'))))
cmd('gzip','-1',D / 'boot.cpio')
observer = 'device' if opts.device_observer else 'tracefs'


def boot(arm, phase, disks, boot_kernel):
    argv=['qemu-system-x86_64','-machine','q35,accel=kvm','-cpu','host','-smp','2',
          '-m','1536','-nodefaults','-no-reboot','-display','none','-nic','none','-monitor','none',
          '-serial','stdio','-kernel',boot_kernel,'-initrd',D / 'boot.cpio.gz','-append',
          f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 syncfs_probe={phase} syncfs_observe={observer} syncfs_config={arm}']
    for i, disk in enumerate(disks):
        argv += ['-drive', f'if=none,id=d{i},file={disk},format=raw,cache=none',
                 '-device',f'virtio-blk-pci,drive=d{i},addr=0x{6+i:x}']
    log = D / f'{arm}-{phase}.log'
    with log.open('xb') as out:
        proc = sp.Popen(argv,stdin=sp.DEVNULL,stdout=out,stderr=sp.STDOUT)
    try:
        if phase=='cold':
            assert proc.wait(75)==0, log.read_text(errors='replace')
        else:
            wait = time.monotonic()+80
            while 'SYNCFS-GUEST-READY' not in log.read_text(errors='replace'):
                assert time.monotonic()<wait and proc.poll() is None, log.read_text(errors='replace')
                time.sleep(.025)
            proc.kill(); assert proc.wait(10)==-9
    finally:
        if proc.poll() is None:
            proc.kill(); proc.wait(10)
    text = log.read_text(errors='replace')
    assert 'SYNCFS-INIT-FAILED' not in text, text
    return text
arms = [(f'{mode}-{state}', kernel) for state in ('plain-seeded', 'cached-seeded') for mode in ('plain','reuse')] + [('fault-plain-seeded', kernel)]
if opts.nonforwarding_kernel:
    arms.insert(0, ('no-forward', opts.nonforwarding_kernel.resolve(strict=True)))
for arm, boot_kernel in arms:
    disks=[D / f'{arm}.{kind}' for kind in ('first','second','custody')]
    for path, length in zip(disks,(512,512,32)):
        with path.open('xb') as f: f.truncate(length<<20)
    cmd('mkfs.ext4','-q',disks[-1])
    text = boot(arm, arm.split('-')[0], disks, boot_kernel)
    if opts.device_observer:
        requests = [('device', u, op) for u, op in re.findall(
            r'^FUSE-DEVICE-REQUEST (\d+) (\d+)$', text, re.M)]
        replies = [('device', u, err) for u, err in re.findall(
            r'^FUSE-DEVICE-REPLY (\d+) (-?\d+)$', text, re.M)]
        assert len({u for _, u, _ in requests}) == len(requests), text
    else:
        counters = re.findall(r'^(?:overrun|commit overrun|dropped events):\s*(\d+)', text, re.M)
        assert counters and all(int(v) == 0 for v in counters) and 'LOST' not in text, text
        requests = re.findall(r'fuse_request_send: connection (\d+) req (\d+) opcode (\d+)', text)
        replies = re.findall(r'fuse_request_end: connection (\d+) req (\d+) len \d+ error (-?\d+)', text)
    synced = [(c, u) for c, u, op in requests if op == '50']
    if arm == 'no-forward':
        assert not synced and 'SYNCFS-RESULT 0' in text.splitlines(), text
        assert any(op == '35' and [e for cc, uu, e in replies if (cc, uu) == (c, u)] == ['0']
                   for c, u, op in requests), text
        print('control: syncfs returned zero without forwarding opcode 50', flush=True)
        continue
    failed = arm.startswith('fault-')
    assert len(synced) == (2 if failed else 1), text
    conn = synced[0][0]
    assert all(c == conn for c, _ in synced), text
    err = 5 if failed else 0
    before_sync = [int(op) for c, u, op in requests[:requests.index((*synced[0], '50'))] if c == conn]
    assert before_sync.count(16) >= 2 and 9 in before_sync and not {18, 20, 25, 30}.intersection(before_sync), text
    after_sync = [(c, u, op) for c, u, op in requests[requests.index((*synced[0], '50')):] if c == conn]
    tested_ops = [(c, u, op) for c, u, op in after_sync if int(op) in (20, 30, 35, 50)]
    assert [int(op) for _, _, op in tested_ops] == ([50, 30, 20, 35, 50] if failed else [50]), text
    for conn, unique, _ in tested_ops:
        assert [int(e) for c, u, e in replies if (c, u) == (conn, unique)] == [-err], text
    assert f'SYNCFS-RESULT {err}' in text.splitlines(), text
    if failed:
        assert 'SYNCFS-AFTER dir=5 file=5 create=5 repeat=5' in text.splitlines(), text
    faults = re.findall(r'^SYNCFS-SELECTOR-READ-EIO (\d+) 5$', text, re.M)
    assert faults == ([synced[0][1]] if failed else []), text
    counts = [x for x in text.splitlines() if x.startswith(('SYNCFS-MEMBER-', 'SYNCFS-RESULT ', 'SYNCFS-SEAL ', 'SYNCFS-SELECTOR-READ-EIO ', 'SYNCFS-AFTER '))]
    print(arm, 'forwarded reply:', -err, *counts, flush=True)
    cold = boot(arm, 'cold', disks, boot_kernel)
    assert all(mark in cold for mark in ('SYNCFS-EXACT-COLD','SYNCFS-COLD-OK','SYNCFS-POST-ERROR-NAME-COLD=absent','SYNCFS-PAIR-NAMESPACE-EXACT')), cold
    print(arm, 'exact cold inode and payload', *(x for x in cold.splitlines() if x.startswith('SYNCFS-POST-ERROR-NAME-COLD=')), flush=True)
