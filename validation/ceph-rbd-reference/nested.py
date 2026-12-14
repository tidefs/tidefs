#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Disposable kernel RBD reference. Four private kernels; no host network or disks."""
import argparse
from contextlib import ExitStack
from collections import Counter
import errno
from pathlib import Path
import hashlib
import os
import re
import runpy
import selectors
import shutil
import socket
import subprocess as sp
import tempfile
import time
import uuid

HERE = Path(__file__).resolve().parent
SLOTS = (1, 2, 3, 6)
MACS = {s: bytes((2, 0, 0, 0, 12, s)) for s in SLOTS}


def require(pred, message):
    if not pred:
        raise RuntimeError(message)


def run(*args, **kw):
    return sp.run(args, check=True, **kw)


def stage(opts, tmp, fsid):
    base = tmp / 'base'
    for subdir in ('bin', 'dev', 'etc', 'proc', 'run', 'state', 'sys', 'root', 'tmp', 'var/lib/ceph', 'var/log/ceph'):
        (base / subdir).mkdir(parents=True, exist_ok=True)
    (base / 'tmp').chmod(0o1777)
    (base / 'var/run').symlink_to('/run')
    (base / 'var/lib/ceph/crash').symlink_to('/run/ceph/crash')
    (base / 'etc/passwd').write_text('root:x:0:0:root:/root:/bin/bash\n')
    (base / 'etc/group').write_text('root:x:0:\n')
    (base / 'etc/nsswitch.conf').write_text('passwd: files\ngroup: files\nhosts: files\n')
    runtime = runpy.run_path(str(HERE.parent / 'power-cut/run.py'))['elf_runtime_paths']

    def copy(path, dest=None):
        path = Path(path)
        dst = base / (dest or path.relative_to('/'))
        dst.parent.mkdir(exist_ok=True, parents=True)
        shutil.copy2(path, dst)

    def binary(path, dest=None):
        copy(path, dest)
        for lib in runtime(Path(path)):
            copy(lib)

    def tool(name):
        path = shutil.which(name)
        require(path is not None, f'missing {name}')
        return Path(path)

    for name in ('bash', 'ip', 'blockdev', 'ceph-mon', 'ceph-osd', 'ceph-mgr', 'rbd', 'python3', 'kmod', 'timeout'):
        binary(tool(name), 'bin/' + name if name != 'python3' else 'usr/bin/python3')
    copy(tool('ceph'), 'bin/ceph')
    copy(opts.busybox, 'bin/busybox')
    copy(HERE / 'nested-init', 'init')
    (base / 'init').chmod(0o755)
    for cmd in ('mount', 'umount', 'sleep', 'dd', 'cmp', 'cat', 'ln', 'mkdir', 'grep', 'sync', 'poweroff', 'dmesg'):
        (base / 'bin' / cmd).symlink_to('busybox')
    (base / 'bin/python3').symlink_to('/usr/bin/python3')
    for directory in ('/usr/lib/python3.12', '/usr/lib/python3/dist-packages', '/usr/share/ceph/mgr'):
        shutil.copytree(directory, base / directory[1:], symlinks=True, ignore=shutil.ignore_patterns('__pycache__'))
    def shared_object(path):
        # A shared object has no PT_INTERP. Resolve with the guest's loader.
        loader = Path('/lib64/ld-linux-x86-64.so.2')
        listing = run(loader, '--list', path, stdout=sp.PIPE, text=True).stdout
        for line in listing.splitlines():
            lib = line.rsplit('=>', 1)[-1].strip().rsplit(' (', 1)[0]
            if lib.startswith('/'):
                copy(lib)

    # Python's extensions may dlopen Ceph DSOs and the manager plugins.
    for module in ('cephfs', 'rados', 'rbd'):
        for extension in (base / 'usr/lib/python3/dist-packages').glob(f'{module}.*.so'):
            shared_object(Path('/') / extension.relative_to(base))
    ceph_plugins = Path('/usr/lib/x86_64-linux-gnu/ceph')
    require(ceph_plugins.is_dir(), 'missing Ceph plugin directory')
    plugin_paths = [p for family in ('erasure-code', 'extblkdev', 'compressor')
                    for p in (ceph_plugins / family).glob('*.so') if p.is_file()]
    classes = ceph_plugins.with_name('rados-classes')
    for name in ('lock', 'rbd', 'journal', 'refcount', 'object_version'):
        path = classes / f'libcls_{name}.so'
        if path.is_file():
            plugin_paths.append(path)
        else:
            require(name not in ('lock', 'rbd'), f'missing RADOS class {name}')
    for plugin in sorted(plugin_paths):
        copy(plugin)
        shared_object(plugin)
    # libceph's Kerberos dependency runs crypto self-tests at load time.
    # Include the matching alias map and crypto modules so kernel requests
    # resolve via kmod as on a normal boot, without altering module bytes.
    modules = opts.modules_root / opts.release
    for pattern in ('modules.*', 'kernel/crypto/**/*.ko*', 'kernel/arch/x86/crypto/**/*.ko*',
                    'kernel/lib/crypto/**/*.ko*', 'kernel/net/ceph/*.ko*', 'kernel/drivers/block/rbd.ko*'):
        for path in modules.glob(pattern):
            if path.is_file():
                copy(path, Path('lib/modules') / opts.release / path.relative_to(modules))
    run('depmod', '-b', base, opts.release)
    (base / 'sbin').mkdir(exist_ok=True)
    (base / 'sbin/modprobe').symlink_to('/bin/kmod')
    run('cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-pthread', '-static', opts.consumer, '-o', base / 'bin/consumer')
    payload = bytearray()
    for block in ((2049, 2050) if opts.wide else (2049, 2050, 2051)):
        s = block ^ 0xefba9eb2872acd30
        for _ in range(4096):
            s ^= (s << 13) & ((1 << 64) - 1)
            s ^= s >> 7
            s ^= (s << 17) & ((1 << 64) - 1)
            payload.append(s & 255)
    (base / 'pattern').write_bytes(payload)
    (base / 'ceph.conf').write_text(f'''[global]
fsid = {fsid}
mon initial members = a,b,c
mon host = [v2:192.0.2.1:3300],[v2:192.0.2.2:3300],[v2:192.0.2.3:3300]
public network = 192.0.2.0/24
auth cluster required = cephx
auth service required = cephx
auth client required = cephx
auth allow insecure global id reclaim = false
ms bind ipv6 = false
ms bind msgr1 = false
ms cluster mode = secure
ms service mode = secure
ms client mode = secure
ms mon cluster mode = secure
ms mon service mode = secure
ms mon client mode = secure
admin socket = /run/$name.asok
debug mon = 0/0
debug rocksdb = 0/0
debug bluestore = 0/0
debug bdev = 0/0
debug osd = 0/0
osd pool default size = 3
osd pool default min size = 2
osd memory target = 536870912
osd_memory_target_autotune = false
[client.admin]
keyring = /admin
''' + ''.join(f'\n[osd.{n-1}]\npublic addr = 192.0.2.{n}\ncluster addr = 192.0.2.{n}\ncrush location = root=default host=reference-{n}\n' for n in (1, 2, 3)))
    run('ceph-authtool', '--create-keyring', base / 'mon.keyring', '--gen-key', '-n', 'mon.', '--cap', 'mon', 'allow *')
    run('ceph-authtool', '--create-keyring', base / 'admin', '--gen-key', '-n', 'client.admin',
        '--cap', 'mon', 'allow *', '--cap', 'mgr', 'allow *', '--cap', 'osd', 'allow *')
    run('ceph-authtool', base / 'mon.keyring', '--import-keyring', base / 'admin')
    cmd = ['monmaptool', '--create', '--fsid', fsid]
    for n, mon in enumerate('abc', 1):
        cmd += ['--addv', mon, f'[v2:192.0.2.{n}:3300]']
    run(*cmd, base / 'monmap')
    for s in SLOTS:
        (base / 'role').write_text(f'slot={s}\nfsid={fsid}\nwide={int(opts.wide)}\n' + (
            f'mon={"abc"[s-1]}\nosd_uuid={uuid.uuid4()}\n' if s != 6 else ''))
        if s != 6:
            with (base / 'osd.key').open('x') as out:
                run('ceph-authtool', '--gen-print-key', stdout=out)
        disk = tmp / f'boot-{s}.raw'
        with disk.open('xb') as f:
            f.truncate(512 << 20)
        run('mkfs.ext4', '-q', '-F', '-d', base, disk)
        (base / 'osd.key').unlink(missing_ok=True)


class Lab:
    def __init__(self, stack, opts, tmp):
        self.stack, self.opts, self.tmp = stack, opts, tmp
        self.poll = stack.enter_context(selectors.DefaultSelector())
        self.vm, self.wire, self.console, self.lines, self.pending = {}, {}, {}, {}, {}
        self.bytes, self.drops = Counter(), Counter()
        self.stopping = set()

    def spawn(self, slot):
        guest, switch = socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM)
        with guest:
            self.wire[slot] = self.stack.enter_context(switch)
            switch.setblocking(False)
            args = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-smp', '2', '-m', '1152',
                    '-no-user-config', '-nodefaults', '-display', 'none', '-monitor', 'none', '-serial', 'stdio',
                    '-no-reboot', '-kernel', str(self.opts.kernel), '-rtc', 'base=utc,clock=host',
                    '-append', f'console=ttyS0 root=/dev/vd{"b" if slot == 6 else "c"} rootfstype=ext4 ro '
                               'init=/init loglevel=4 panic=-1 net.ifnames=0',
                    '-netdev', f'socket,id=n,fd={guest.fileno()}',
                    '-device', f'virtio-net-pci,netdev=n,mac={MACS[slot].hex(":")}']
            for i, disk in enumerate([self.opts.out / f'state-{slot}.raw'] +
                                     ([self.opts.out / f'osd-{slot}.raw'] if slot != 6 else [])):
                args += ['-drive', f'if=none,id=d{i},file={disk},format=raw,cache=none',
                         '-device', f'virtio-blk-pci,drive=d{i},serial=reference-{i}']
            args += ['-drive', f'if=none,id=root,file={self.tmp / f"boot-{slot}.raw"},format=raw,cache=none,readonly=on',
                     '-device', 'virtio-blk-pci,drive=root,serial=reference-root']
            p = sp.Popen(args, pass_fds=(guest.fileno(),), stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.STDOUT)
        self.vm[slot] = p
        self.stack.callback(p.stdin.close)
        self.stack.callback(p.stdout.close)

        def stop():
            if p.poll() is None:
                p.kill()
            p.wait(timeout=10)
        self.stack.callback(stop)
        self.console[slot] = self.stack.enter_context((self.opts.out / f'guest-{slot}.log').open('xb'))
        self.lines[slot], self.pending[slot] = [], b''
        self.poll.register(p.stdout, selectors.EVENT_READ, (slot, 'console'))
        self.poll.register(switch, selectors.EVENT_READ, (slot, 'wire'))

    def send(self, slot, action):
        if action == 'STOP':
            self.stopping.add(slot)
        print(f'HOST {slot}: {action}', flush=True)
        self.vm[slot].stdin.write((action + '\n').encode())
        self.vm[slot].stdin.flush()

    def wait(self, name, test, limit):
        deadline = time.monotonic() + limit
        while not test():
            left = deadline - time.monotonic()
            require(left > 0, f'timed out awaiting {name}')
            for key, _ in self.poll.select(min(1, left)):
                slot, stream = key.data
                if stream == 'wire':
                    frame = key.fileobj.recv(65536)
                    require(len(frame) >= 14 and frame[6:12] == MACS[slot], 'invalid private Ethernet frame')
                    for target, wire in self.wire.items():
                        if target == slot or not (frame[0] & 1 or frame[:6] == MACS[target]):
                            continue
                        try:
                            wire.send(frame)
                        except OSError as e:
                            if e.errno in (errno.ECONNREFUSED, errno.ENOTCONN):
                                # Serial EOF can lag closure of the QEMU socket.
                                # EOF still requires a clean marker and exit status.
                                require(target in self.stopping or
                                        f'REFERENCE-DONE {target}' in self.lines[target],
                                        f'guest {target} disconnected before shutdown')
                            elif e.errno in (errno.EAGAIN, errno.ENOBUFS):
                                self.drops[slot, target] += 1
                            else:
                                raise
                        else:
                            self.bytes[slot, target] += len(frame)
                    continue
                chunk = os.read(key.fd, 65536)
                if not chunk:
                    self.poll.unregister(key.fileobj)
                    self.poll.unregister(self.wire.pop(slot))
                    require(f'REFERENCE-DONE {slot}' in self.lines[slot] and self.vm[slot].wait(5) == 0,
                            f'guest {slot} exited unexpectedly')
                    continue
                self.console[slot].write(chunk)
                self.console[slot].flush()
                *lines, self.pending[slot] = (self.pending[slot] + chunk).split(b'\n')
                require(len(self.pending[slot]) < 65536, 'oversized console line')
                for data in lines:
                    line = data.decode(errors='replace').rstrip('\r')
                    self.lines[slot].append(line)
                    require(not any(x in line for x in ('REFERENCE-FAIL', 'Kernel panic', 'Out of memory: Killed')), f'{slot}: {line}')
                    if line.startswith(('REFERENCE-', 'CUT-TIMING', 'WIDE-SAMPLES')):
                        print(f'{slot}: {line}', flush=True)

    def marker(self, slot, prefix):
        return any(x.startswith(prefix) for x in self.lines[slot])


def exercise(opts, tmp):
    with ExitStack() as stack:
        lab = Lab(stack, opts, tmp)
        for s in SLOTS:
            lab.spawn(s)
        lab.wait('three-member monitor quorum', lambda: lab.marker(6, 'REFERENCE-QUORUM'), 180)
        for s in (1, 2, 3):
            lab.send(s, 'OSD')
            lab.wait(f'OSD {s}', lambda: lab.marker(s, 'REFERENCE-OSD'), 90)
        lab.send(1, 'MGR')
        lab.wait('manager', lambda: lab.marker(1, 'REFERENCE-MGR'), 90)
        lab.send(6, 'PROBE')
        lab.wait('clean placement, durable seed and exact read-only reopen', lambda: lab.marker(6, 'REFERENCE-PRIMED'), 180)
        if opts.wide:
            for batch in range(1, 4):
                before = len(lab.lines[6]); wire = lab.bytes.copy()
                lab.send(6, f'TIME-WIDE-{batch}')
                marker = f'WIDE-SAMPLES rbd {batch} '
                lab.wait(marker, lambda: lab.marker(6, marker), 120)
                [line] = [line for line in lab.lines[6][before:] if line.startswith(marker)]
                elapsed, *ns = map(int, line.split()[3:])
                require(len(ns) == 64 and sum(ns) <= elapsed and min(ns) > 0,
                        'invalid or incomplete timing samples')
                tx, rx = (sum(lab.bytes[a, b] - wire[a, b] for a, b in lab.bytes
                              if (a if send else b) == 6) for send in (True, False))
                require(tx > 0 and rx > 0, 'no Ceph network traffic during timed batch')
                print(f'HOST wide batch {batch} Ethernet bytes: {tx} out, {rx} in', flush=True)
        else:
            for arm in ('hot', 'miss', 'miss', 'hot', 'hot', 'miss'):
                before = len(lab.lines[6]); wire = lab.bytes.copy()
                lab.send(6, 'time-' + arm)
                lab.wait(f'32 exact {arm} samples', lambda: any(re.fullmatch(rf'CUT-TIMING {arm} 32 (?:\d+\.\d+ ){{4}}\d+\.\d+', line)
                         for line in lab.lines[6][before:]), 135)
                tx, rx = (sum(lab.bytes[a, b] - wire[a, b] for a, b in lab.bytes if (a if send else b) == 6) for send in (True, False))
                require(tx > 0 and rx > 0, 'no Ceph network traffic during timed batch')
                print(f'HOST {arm} Ethernet bytes: {tx} out, {rx} in (includes conditioning)', flush=True)
        lab.wait('read-only unmap and clean PGs', lambda: 6 not in lab.wire, 60)
        for s in (3, 2, 1):
            lab.send(s, 'STOP')
            lab.wait(f'guest {s} stopped', lambda: s not in lab.wire, 90)
        boots = {line.split()[-1] for s in SLOTS for line in lab.lines[s] if line.startswith('REFERENCE-BOOT ')}
        require(len(boots) == 4, 'missing distinct guest kernels')
        require(not lab.drops, f'private Ethernet switch dropped frames: {dict(lab.drops)}')
        print(f'PASS: exact direct RBD probes on four kernels; switch drops={dict(lab.drops)}', flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ('kernel', 'busybox', 'consumer', 'out'):
        p.add_argument(name, type=Path)
    p.add_argument('--wide', action='store_true', help='time three 64-read constant 128 KiB batches')
    p.add_argument('--release', default=os.uname().release, help='kernel release for exact module artifacts')
    p.add_argument('--modules-root', type=Path, default=Path('/lib/modules'),
                   help='directory containing the matching kernel release')
    opts = p.parse_args()
    opts.out = opts.out.resolve()
    require('/' not in opts.release and opts.release, 'invalid module release')
    require(any((opts.modules_root / opts.release).glob('kernel/drivers/block/rbd.ko*')),
            'missing RBD module for the selected kernel release')
    require(os.access('/dev/kvm', os.R_OK | os.W_OK), 'KVM required')
    require(all(p.is_file() for p in (opts.kernel, opts.busybox, opts.consumer)), 'missing runtime input')
    require(not any(x in str(opts.out) for x in ',\n'), 'QEMU path contains a separator')
    require(shutil.disk_usage(opts.out.parent).free > 9 << 30, 'insufficient space for private disks')
    os.umask(0o077)
    opts.out.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(prefix='staging-', dir=opts.out) as temp:
        tmp = Path(temp)
        for n in SLOTS:
            state = opts.out / f'state-{n}.raw'
            with state.open('xb') as f:
                f.truncate(384 << 20)
            run('mkfs.ext4', '-q', '-F', state)
            if n != 6:
                with (opts.out / f'osd-{n}.raw').open('xb') as f:
                    f.truncate(2 << 30)
        run('ceph', '--version')
        for path in (opts.kernel, opts.busybox, opts.consumer):
            with path.open('rb') as f:
                print(f'SHA256 {hashlib.file_digest(f, "sha256").hexdigest()} {path.name}', flush=True)
        stage(opts, tmp, str(uuid.uuid4()))
        exercise(opts, tmp)


if __name__ == '__main__':
    main()
