#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the installed ordinary named filesystem with guest and host Linux."""
import argparse
import array
import hashlib
import json
from contextlib import nullcontext
import os
import runpy
import secrets
import select
import socket
import subprocess as sp
import tempfile
from pathlib import Path

fixture = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('cli', type=Path)
parser.add_argument('guest_kernel', type=Path)
parser.add_argument('guest_busybox', type=Path)
parser.add_argument('out', type=Path)
parser.add_argument('--guest-virtiofs', type=Path)
parser.add_argument('--guest-x86-kvm', action='store_true', help='boot the packaged x86-64 kernel under KVM')
parser.add_argument('--inflight-reset', action='store_true')
parser.add_argument('--scratch', type=Path, default=Path('/dev/shm'))
opts = parser.parse_args()
cli = opts.cli.resolve(strict=True)
logs = opts.out.resolve()
logs.mkdir(mode=0o700)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
vm = runpy.run_path(str(fixture / 'reset.py'))
ram_bytes = 768 << 20 if opts.guest_x86_kvm else vm['RAM']
guest_base = 0 if opts.guest_x86_kvm else 0x40000000


def ctl(*args, expected=0):
    p = sp.run([cli, *args], text=True, capture_output=True, env=env, timeout=30)
    assert p.returncode == expected, (args, p)
    return p


def reset_held(qmp, console, workerlog, guest, backend, gate):
    read = vm['lines']
    vm['until'](lambda: 'm4:named-before-reset-synced' in read(console), guest, backend)
    vm['until'](lambda: vm['HOLD'] in read(workerlog), guest, backend)
    start = len(read(console))

    def release(control, out):
        vm['until'](lambda: vm['ENABLE_REQ'] in read(console)[start:], guest, backend)
        assert not select.select([control], [], [], 0.1)[0], 'reset returned with write held'
        assert vm['STOP_ACK'] not in read(console)[start:], 'queue stopped with write held'
        print('queue disable observed with the write held', file=out, flush=True)
        vm['release_write'](gate)

    with vm['qmp_reset'](qmp, logs / 'reset.qmp.log', release) as quit_vm:
        vm['until'](lambda: read(console).count('m4:linux-online') == 2, guest)
        assert backend.wait(timeout=10) == 1, 'reset without DESTROY reported a clean detach'
        assert guest.poll() is None, 'backend did not stop before guest exit'
        trace = read(console)[start:]
        stop = [line for line in trace if line in (vm['STOP_REQ'], vm['STOP_ACK'])]
        assert stop == [vm['STOP_REQ'], vm['STOP_ACK']] * 2 and vm['NEW_RING'] not in trace, trace
        vm['markers'](console, ['m4:linux-online', 'm4:named-before-reset-synced', 'm4:linux-online'])
        observed = read(workerlog)
        assert [x for x in observed if x.startswith('guest-block ')] == [vm['HOLD'], vm['RELEASE']], observed
        assert any('VMM stopped both queues without FUSE_DESTROY' in x for x in observed), observed
        quit_vm()
        assert guest.wait(timeout=10) == 0


def attach(devs, target, pool, mount, mode, supplied_ram=None):
    ram_scope = vm['guest_ram'](ram_bytes) if supplied_ram is None else nullcontext(supplied_ram)
    with tempfile.TemporaryDirectory(dir=opts.scratch, prefix='named-vf-') as name, ram_scope as ram:
        work = Path(name)
        tree = work / 'init'
        vm['stage'](tree, opts.guest_busybox, 'named-init')
        if opts.guest_virtiofs:
            vm['install'](tree, 'virtiofs.ko', opts.guest_virtiofs)
        cc = os.environ.get('GUEST_CC', 'cc' if opts.guest_x86_kvm else 'aarch64-linux-gnu-gcc')
        sp.run([cc, '-std=c11', '-O2', '-static', '-Wall', '-Wextra', '-Werror', fixture/'named.c', '-o', tree/'bin/probe'], check=True)
        initrd = vm['archive'](tree, work/'guest.cpio')
        path = work / 'socket'
        console, workerlog = logs / f'{mode}.console', logs / f'{mode}.worker'
        if opts.guest_x86_kvm:
            cmd = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm,memory-backend=ram', '-cpu', 'host']
            boot = 'console=ttyS0,115200 quiet nokaslr rdinit=/init panic=-1'
        else:
            cmd = ['qemu-system-aarch64', '-machine', 'virt,accel=tcg,memory-backend=ram', '-cpu', 'cortex-a57']
            boot = 'console=ttyAMA0 rdinit=/init panic=-1 loglevel=4'
        cmd += ['-m', f'{ram_bytes >> 20}M', '-smp', '1', '-nodefaults', '-nic', 'none', '-nographic', '-monitor', 'none', '-serial', 'stdio',
               '-object', f'memory-backend-file,id=ram,share=on,size={ram_bytes},mem-path=/proc/{os.getpid()}/fd/{ram}',
               '-kernel', opts.guest_kernel, '-initrd', initrd, '-append', boot,
               '-chardev', f'socket,id=fs,path={path}', '-device', 'vhost-user-fs-pci,chardev=fs,queue-size=16,tag=tidefs-named']
        owner_env = env
        if mode == 'reset':
            qmp, gate, shim = (work / f for f in ('qmp', 'hold', 'hold-write.so'))
            os.mkfifo(gate, 0o600)
            sp.run(['cc', '-shared', '-fPIC', '-Wextra', '-Wall', '-Werror',
                    fixture.parent / 'guest-block' / 'hold-write.c', '-ldl', '-o', shim], check=True)
            owner_env = dict(env, LD_PRELOAD=str(shim), TIDEFS_TEST_GUEST_MEMBER=str(devs[1]),
                             TIDEFS_TEST_GUEST_NAMED='1', TIDEFS_TEST_GUEST_WRITE_GATE=str(gate))
            cmd += ['-qmp', f'unix:{qmp},server=on,wait=off',
                    '-trace', 'enable=vhost_user_write', '-trace', 'enable=vhost_user_read']
        with socket.socket(socket.AF_UNIX) as listen:
            listen.bind(str(path)); listen.listen(1); listen.settimeout(8)
            with vm['child'](cmd, console, stdin=sp.PIPE) as guest:
                tx, rx = socket.socketpair(type=socket.SOCK_SEQPACKET)
                with tx, rx, listen.accept()[0] as peer:
                    tx.sendmsg([b'TFS1'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [peer.fileno(), ram]))])
                    args = [cli, 'filesystem', 'guest', target, *devs, '--vmm-pid', str(guest.pid), '--guest-base', str(guest_base), '--ram-bytes', str(ram_bytes)]
                    with vm['child'](args, workerlog, stdin=rx, env=owner_env) as backend:
                        peer.close(); tx.close(); rx.close()
                        try:
                            vm['until'](lambda: 'm4:linux-online' in vm['lines'](console), guest, backend)
                            guest.stdin.write(f'{mode}\n'.encode()); guest.stdin.flush()
                            if mode != 'reset':
                                vm['until'](lambda: f'm4:named-{mode}-pass' in vm['lines'](console), guest, backend)
                            else:
                                vm['until'](lambda: vm['HOLD'] in vm['lines'](workerlog), guest, backend)
                            refused = ctl('pool', 'import', pool, '--mountpoint', mount, *devs, expected=1)
                            text = refused.stderr
                            if 'log: /run/tidefs/automatic-mounts/' in text:
                                path = text.strip().rsplit('log: ', 1)[1]
                                text += Path(path).read_text()
                            print(f'{mode} second import refused: {text[-1200:]}')
                            assert 'another owner holds the pool' in text.lower(), refused
                            if mode == 'reset':
                                reset_held(qmp, console, workerlog, guest, backend, gate)
                            elif mode == 'cut':
                                guest.kill()
                                assert guest.wait(timeout=10) == -9
                                assert backend.wait(timeout=10) == 1
                                text = workerlog.read_text()
                                assert any(x in text for x in ('VMM disconnected before reporting both queue cursors', 'file queue event disconnected', 'Connection reset by peer')), text
                                print('NAMED-VIRTIOFS-VMM-LOSS-REFUSED-CLEAN-EXPORT')
                            else:
                                guest.stdin.write(b'detach\n'); guest.stdin.flush()
                                assert guest.wait(timeout=25) == 0
                                assert backend.wait(timeout=10) == 0
                                vm['markers'](console, ['m4:linux-online', f'm4:named-{mode}-pass', 'm4:named-unmounted', 'm4:init-exit=0'])
                        finally:
                            print(console.read_text(errors='replace')[-2500:])
                            print(workerlog.read_text(errors='replace')[-2500:])
    print(f'NAMED-VIRTIOFS-{mode}-PASS-SECOND-OWNER-REFUSED')


def check_label(pool, devs, expected):
    report = ctl('pool', 'scan', '--json', *devs)
    label, = json.loads(report.stdout)['devices']
    assert label['label_valid'] and label['pool_name'] == pool, label
    assert label['pool_state'] == expected, label
    print(f'NAMED-VIRTIOFS-MEMBER-LABEL-{expected}')


def syncdir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


with tempfile.TemporaryDirectory(prefix='named-virtiofs-') as name:
    root = Path(name); pool = 'qavf' + secrets.token_hex(4); target = pool + '/parent/home'; member = root/'member'
    with member.open('xb') as f: f.truncate(128 << 20)
    devs = ('--devices', member)
    ctl('pool', 'create', pool, '--file-devices', '--no-mount', *devs)
    ctl('filesystem', 'create', pool+'/parent', '--no-mount', *devs)
    ctl('filesystem', 'create', target, '--no-mount', *devs)
    mount = root/'mount'; mount.mkdir(); child = root/'child'; child.mkdir()
    ctl('pool', 'import', pool, '--mountpoint', mount, *devs)
    try:
        ctl('filesystem', 'mount', target, child)
        folder = child/'subdir'; folder.mkdir(mode=0o701)
        original = folder/'ordinary'; created = folder/'guest'
        with original.open('xb') as f:
            os.fchmod(f.fileno(), 0o640)
            f.write(b'ordinary named filesystem\n'); f.flush(); os.fsync(f.fileno())
        syncdir(folder); syncdir(child)
        ctl('filesystem', 'umount', target)
    finally:
        ctl('pool', 'export', pool)
    attach(devs, target, pool, mount, 'rw')
    ctl('pool', 'import', pool, '--mountpoint', mount, *devs)
    try:
        ctl('filesystem', 'mount', target, child)
        assert original.read_bytes() == b'ordinary named filesystem\n' and original.stat().st_mode & 0o777 == 0o640
        assert created.read_bytes() == b'guest bytes after directory sync\n' and created.stat().st_mode & 0o777 == 0o620
        assert folder.stat().st_mode & 0o777 == 0o701
        ctl('filesystem', 'umount', target)
    finally:
        ctl('pool', 'export', pool)
    print('NAMED-RW-COLD-HOST-FUSE-HANDBACK-PASS')
    ctl('filesystem', 'set', pool+'/parent', 'access.readonly=on', *devs)
    def digest():
        with member.open('rb') as f: return hashlib.file_digest(f, 'sha256').hexdigest()
    before = digest()
    attach(devs, target, pool, mount, 'ro')
    assert digest() == before
    print('INHERITED-READONLY-MEMBER-BYTE-IDENTICAL')

    ctl('filesystem', 'set', pool+'/parent', 'access.readonly=-', *devs)
    attach(devs, target, pool, mount, 'cut')
    # The dead backend left ACTIVE media, not a clean export. A new
    # background owner must still acquire the exclusive recovery claim.
    check_label(pool, devs, 'ACTIVE')
    recovered = ctl('pool', 'import', pool, '--mountpoint', mount, *devs)
    (logs/'cut.host-recovery').write_text(recovered.stdout + recovered.stderr)
    try:
        ctl('filesystem', 'mount', target, child)
        assert original.read_bytes() == b'ordinary named filesystem\n'
        assert created.read_bytes() == b'guest bytes after directory sync\n'
        assert (folder/'cut').read_bytes() == b'named bytes acknowledged before VMM loss\n'
        assert (folder/'cut').stat().st_mode & 0o777 == 0o620
        ctl('filesystem', 'umount', target)
    finally:
        ctl('pool', 'export', pool)
    check_label(pool, devs, 'EXPORTED')
    print('NAMED-VIRTIOFS-VMM-CUT-COLD-HOST-FUSE-RECOVERED-EXACTLY')

    if opts.inflight_reset:
        def verify_reset_host(label, active, replacement):
            args = [cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mount, *devs]
            check_label(pool, devs, 'ACTIVE' if active else 'EXPORTED')
            with vm['child'](args, logs / f'{label}.host-recovery', env=env) as owner:
                vm['until'](lambda: sp.run(['mountpoint', '-q', mount]).returncode == 0, owner)
                ctl('filesystem', 'mount', target, child)
                assert (folder / 'reset').read_bytes() == b'A' * 32 + b'\xcb' * 64 + b'A' * 32
                assert (folder / 'reset').stat().st_mode & 0o777 == 0o620
                assert original.read_bytes() == b'ordinary named filesystem\n'
                assert created.read_bytes() == b'guest bytes after directory sync\n'
                successor = folder / 'successor'
                if replacement:
                    assert successor.read_bytes() == b'replacement\n' and successor.stat().st_mode & 0o777 == 0o620
                else:
                    assert not successor.exists()
                ctl('filesystem', 'umount', target)
                ctl('pool', 'export', pool)
                assert owner.wait(timeout=10) == 0

        with vm['guest_ram'](ram_bytes) as ram:
            attach(devs, target, pool, mount, 'reset', ram)
            verify_reset_host('reset', active=True, replacement=False)
            vm['scrub_ram'](ram)
            attach(devs, target, pool, mount, 'successor', ram)
            verify_reset_host('successor', active=False, replacement=True)
        print('NAMED-VIRTIOFS-HELD-RESET-HOST-AND-REPLACEMENT-PASS')
