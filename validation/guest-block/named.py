#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise a named local volume from Linux ublk through a real guest and back."""
import argparse
import hashlib
import json
import os
import secrets
import subprocess as sp
import tempfile
from contextlib import contextmanager
from pathlib import Path
import runpy

HERE = Path(__file__).resolve().parent
HELPERS = runpy.run_path(str(HERE / 'reset.py'))
child, until, lines, qmp_reset = (HELPERS[n] for n in ('child', 'until', 'lines', 'qmp_reset'))
BLOCK = 4096


def run(opts, scratch):
    pool = 'guest' + secrets.token_hex(4)
    ds = pool + '/parent/volume'
    dest = opts.artifacts
    member = dest / 'member'
    with member.open('xb') as f:
        f.truncate(128 << 20)
    devices = ('--devices', member)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    probe, initrd = scratch / 'probe', scratch / 'guest.cpio.gz'
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            HERE / 'named.c', '-o', probe], check=True)
    with initrd.open('xb') as f:
        sp.run([HERE / 'mkinitrd.sh', opts.busybox], stdout=f, check=True,
               env=dict(env, TMPDIR=str(scratch), TIDEFS_TEST_GUEST_RESET=str(probe)))

    def ctl(*args, expected=0):
        p = sp.run([opts.cli, *args], env=env, text=True, capture_output=True, timeout=30)
        assert p.returncode == expected, (args, p)
        return p

    def digest():
        with member.open('rb') as f:
            return hashlib.file_digest(f, 'sha256').hexdigest()

    def disk():
        p = sp.run([opts.cli, 'pool', 'status', pool, '--json'], env=env,
                   text=True, capture_output=True, timeout=8)
        if p.returncode == 0:
            for row in json.loads(p.stdout).get('block_attachments', []):
                if row['volume'] == 'parent/volume' and row.get('device'):
                    candidate = Path(row['device'])
                    if candidate.is_block_device():
                        return candidate
        return None

    @contextmanager
    def ublk(label):
        with child([opts.cli, 'block', 'attach', ds, '--queue-depth', '8', *devices],
                   dest / (label + '.log'), env=env) as owner:
            until(disk, owner)
            dev = disk()
            assert dev is not None
            try:
                yield dev
            finally:
                ctl('pool', 'export', pool)
                assert owner.wait(timeout=20) == 0 and not dev.exists()

    def boot(sock, mode, qmp):
        qemu = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm,memory-backend=ram',
                '-cpu', 'host', '-nodefaults', '-no-user-config', '-m', '256M',
                '-object', 'memory-backend-memfd,id=ram,size=256M,share=on',
                '-display', 'none', '-monitor', 'none', '-nic', 'none', '-serial', 'stdio',
                '-kernel', opts.kernel, '-initrd', initrd,
                '-append', f'console=ttyS0 rdinit=/init panic=-1 loglevel=3 tidefs_probe={mode}',
                '-chardev', f'socket,id=tide,path={sock}', '-device',
                'vhost-user-blk-pci,chardev=tide,num-queues=1,queue-size=128,disable-legacy=on']
        return ([*qemu, '-qmp', f'unix:{qmp},server=on,wait=off'] if qmp
                else [*qemu, '-no-reboot'])

    def serve(name, sock):
        return [opts.cli, 'block', 'guest', name, '--socket', sock, *devices]

    def vm(label, readonly):
        sock, other = scratch / 'block.sock', scratch / 'other.sock'
        control = None if readonly else scratch / 'qmp'
        console = dest / (label + '.console')
        with child(serve(ds, sock), dest / (label + '.log'), env=env) as owner:
            until(sock.is_socket, owner)
            conflict = ctl(*serve(ds, other)[1:], expected=1)
            assert 'already imported' in conflict.stderr.lower() and not other.exists(), conflict
            with child(boot(sock, 'named-ro' if readonly else 'named-rw', control), console) as guest:
                if readonly:
                    assert guest.wait(timeout=45) == 0
                    assert 'named block: readonly and exact' in lines(console)
                    assert 'guest-block probe exit=0' in lines(console)
                else:
                    until(lambda: 'named block: write and Linux flush completed' in lines(console),
                          guest, owner)
                    with qmp_reset(control, dest / 'reset.log', None) as quit_vm:
                        until(lambda: 'named block: reset read exact; successor data completed'
                              in lines(console), guest, owner)
                        quit_vm()
                        assert guest.wait(timeout=15) == 0
            assert owner.wait(timeout=15) == 0 and not sock.exists()

    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *devices)
    ctl('filesystem', 'create', pool + '/parent', '--no-mount', *devices)
    ctl('volume', 'create', ds, '--size', str(8 << 20), *devices)
    with ublk('host-seed') as dev, dev.open('r+b', buffering=0) as f:
        assert os.pwrite(f.fileno(), b'A' * BLOCK, BLOCK) == BLOCK
        os.fsync(f.fileno())
    before = digest()
    bad = scratch / 'invalid.sock'
    refused = ctl(*serve(pool + '/absent', bad)[1:], expected=1)
    assert 'dataset not found in catalog' in refused.stderr and not bad.exists() and digest() == before, refused
    for label, kind, name in (('direct', 'volume', ds), ('inherited', 'filesystem', pool + '/parent')):
        ctl(kind, 'set', name, 'access.readonly=on', *devices)
        before = digest()
        vm(label, True)
        assert digest() == before, label
        ctl(kind, 'set', name, 'access.readonly=-', *devices)
        print('NAMED-GUEST-READONLY', label, flush=True)
    vm('writer', False)
    with ublk('host-reopen') as dev, dev.open('rb', buffering=0) as f:
        for n, expected in enumerate((0, ord('A'), ord('B'), ord('C'), 0)):
            assert os.pread(f.fileno(), BLOCK, n * BLOCK) == bytes([expected]) * BLOCK, n
    print('NAMED-GUEST-RESET-AND-UBLK-HANDBACK-PASS', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('cli', 'kernel', 'busybox', 'artifacts'):
        parser.add_argument(arg, type=Path)
    opts = parser.parse_args()
    opts.artifacts.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(dir='/dev/shm', prefix='tfg-') as name:
        run(opts, Path(name))


if __name__ == '__main__':
    main()
