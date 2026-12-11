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
from symbols import probe_ranges

here = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description="Check recovery after an ordinary FUSE syncfs final-barrier failure")
for argument in ('cli', 'kernel', 'busybox', 'artifacts'):
    parser.add_argument(argument, type=Path)
opts = parser.parse_args()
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
(root / 'symbols').write_text(','.join(probe_ranges(cli)) + '\n')
with (D / 'boot.cpio').open('xb') as archive:
    cmd('cpio','--null','--quiet','-o','-H','newc',cwd=root,stdout=archive,
        input=b''.join(os.fsencode(str(p.relative_to(root)))+b'\0' for p in sorted(root.rglob('*'))))
cmd('gzip','-1',D / 'boot.cpio')
def boot(arm, phase, disks):
    argv=['qemu-system-x86_64','-machine','q35,accel=kvm','-cpu','host','-smp','2',
          '-m','1536','-nodefaults','-no-reboot','-display','none','-nic','none','-monitor','none',
          '-serial','stdio','-kernel',kernel,'-initrd',D / 'boot.cpio.gz','-append',
          f'console=ttyS0 rdinit=/init loglevel=4 panic=-1 syncfs_probe={phase}']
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
for arm in ('clean','fault'):
    disks=[D / f'{arm}.{kind}' for kind in ('first','second','custody')]
    for path, length in zip(disks,(512,512,32)):
        with path.open('xb') as f: f.truncate(length<<20)
    cmd('mkfs.ext4','-q',disks[-1])
    text=boot(arm,arm,disks)
    counters = re.findall(r'^(?:overrun|commit overrun|dropped events):\s*(\d+)', text, re.M)
    assert counters and all(int(v) == 0 for v in counters) and 'LOST' not in text, text
    requests = re.findall(r'fuse_request_send: connection (\d+) req (\d+) opcode (\d+)', text)
    synced = [(c, u) for c, u, op in requests if op == '50']
    assert len(synced) == (2 if arm == 'fault' else 1), text
    conn = synced[0][0]
    assert all(c == conn for c, _ in synced), text
    replies = re.findall(r'fuse_request_end: connection (\d+) req (\d+) len \d+ error (-?\d+)', text)
    err = 5 if arm == 'fault' else 0
    before_sync = [int(op) for c, u, op in requests[:requests.index((*synced[0], '50'))] if c == conn]
    assert 35 in before_sync and not {18, 20, 25, 30}.intersection(before_sync), text
    after_sync = [(c, u, op) for c, u, op in requests[requests.index((*synced[0], '50')):] if c == conn]
    tested_ops = [(c, u, op) for c, u, op in after_sync if int(op) in (20, 30, 35, 50)]
    assert [int(op) for _, _, op in tested_ops] == ([50, 30, 20, 35, 50] if arm == 'fault' else [50]), text
    for conn, unique, _ in tested_ops:
        assert [int(e) for c, u, e in replies if (c, u) == (conn, unique)] == [-err], text
    assert f'SYNCFS-RESULT {err}' in text, text
    if arm == 'fault':
        assert 'SYNCFS-AFTER dir=5 file=5 create=5 repeat=5' in text, text
    marker='INJECTED-SYNCFS-FINAL-MEMBER-EIO'
    assert text.count(marker)==(1 if arm=='fault' else 0), text
    print(arm, 'forwarded reply:', -err, *(x for x in text.splitlines() if x.startswith('SYNCFS-AFTER')), flush=True)
    cold=boot(arm,'cold',disks)
    assert all(mark in cold for mark in ('SYNCFS-EXACT-COLD','SYNCFS-COLD-OK','SYNCFS-POST-ERROR-NAME-COLD=absent')), cold
    print(arm, 'exact cold inode and payload', *(x for x in cold.splitlines() if x.startswith('SYNCFS-POST-ERROR-NAME-COLD=')), flush=True)
