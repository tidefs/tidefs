#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Matched ordinary guest volume and OpenZFS zvol via a real Linux guest."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import shutil
import socket
import statistics
import subprocess as sp
import tempfile
import time

HERE = Path(__file__).resolve().parent
HELPERS = runpy.run_path(str(HERE / 'reset.py'))
child, until = HELPERS['child'], HELPERS['until']
BYTES = 8 << 20
MEMBER_BYTES = 192 << 20
QEMU = ['qemu-system-x86_64', '-nodefaults', '-no-user-config', '-display', 'none',
        '-monitor', 'none']


def initrd(scratch, busybox, env):
    layout = scratch / 'initrd-layout'
    layout.mkdir()
    shutil.copyfile(HERE / 'mkinitrd.sh', layout / 'mkinitrd.sh')
    probe = layout / 'probe'
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            HERE / 'measure.c', '-o', probe], check=True)
    (layout / 'init').write_text('''#!/bin/sh
set -eu
export PATH=/bin
mount -t devtmpfs devtmpfs /dev
exec </dev/console >/dev/console 2>&1
trap 'rc=$?; echo "guest comparison exit=$rc"; /bin/busybox poweroff -f' EXIT
mount -t sysfs sysfs /sys
mkdir -p /proc
mount -t proc proc /proc
selector=
for word in $(cat /proc/cmdline); do
    case "$word" in tidefs_case=*) selector=${word#tidefs_case=};; esac
done
case "$selector" in measure|verify) ;; *) exit 2;; esac
for i in 1 2 3 4 5; do
    if [ -b /dev/vda ]; then break; fi
    sleep 1
done
[ "$(basename "$(readlink -f /sys/class/block/vda/device/driver)")" = virtio_blk ]
if [ "$selector" = measure ]; then
    [ "$(cat /sys/class/block/vda/queue/write_cache)" = 'write back' ]
fi
/bin/reset-probe "$selector"
''')
    archive = scratch / 'guest.cpio.gz'
    with archive.open('xb') as f:
        sp.run(['/bin/sh', layout / 'mkinitrd.sh', busybox], stdout=f, check=True,
               env=dict(env, TMPDIR=str(scratch), TIDEFS_TEST_GUEST_RESET=str(probe)))
    return archive


def qmp_request(stream, command, **args):
    stream.write(json.dumps({'execute': command, 'arguments': args}).encode() + b'\n')
    for _ in range(32):
        row = json.loads(stream.readline())
        if 'error' in row:
            raise RuntimeError(f'{command}: {row}')
        if 'return' in row:
            return row['return']
    raise RuntimeError(f'{command}: no QMP reply')


def run(opts, scratch):
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
    cpus = sorted(os.sched_getaffinity(0)); assert len(cpus) >= 2, cpus
    backend_cpu, vmm_cpu = cpus[-2:]
    print(f'backend_cpu={backend_cpu} vmm_cpu={vmm_cpu} affinity={cpus}', flush=True)
    archive = initrd(scratch, opts.busybox, env)
    report = {}

    def cli(*args, **kw):
        return sp.run([opts.cli, *args], env=env, check=True, timeout=30, **kw)

    def zfs(binary, *args, **kw):
        return sp.run([opts.zfs_sbin / binary, *args], env=env, check=True, timeout=30, **kw)

    def boot(sock, mode, log):
        cmd = ['taskset', '-c', str(vmm_cpu), *QEMU,
               '-machine', 'q35,accel=kvm,memory-backend=ram', '-cpu', 'host', '-smp', '1',
               '-m', '256M', '-object', 'memory-backend-memfd,id=ram,size=256M,share=on',
               '-nic', 'none', '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel,
               '-initrd', archive, '-append', f'console=ttyS0 rdinit=/init loglevel=3 panic=-1 tidefs_case={mode}',
               '-chardev', f'socket,id=tide,path={sock}', '-device',
               'vhost-user-blk-pci,chardev=tide,num-queues=1,queue-size=128,disable-legacy=on,config-wce=off,discard=off,write-zeroes=off']
        with child(cmd, log, env=env) as vm:
            assert vm.wait(timeout=110) == 0, log
        text = log.read_text()
        assert 'guest comparison exit=0' in text, log
        if mode == 'verify':
            assert 'full cold reopen exact (2048 blocks)' in text, log
        return text

    @contextmanager
    def serve_tide_block(pool, member, sock, log):
        cmd = ['taskset', '-c', str(backend_cpu), opts.cli, 'block', 'guest', pool + '/bench',
               '--socket', sock, '--devices', member]
        with child(cmd, log, env=env) as proc:
            until(sock.is_socket, proc)
            yield
            assert proc.wait(timeout=15) == 0 and not sock.exists(), log

    @contextmanager
    def qemu_zvol(device, sock, log, writable):
        qmp = scratch / 'backend.qmp'
        qmp.unlink(missing_ok=True)
        cmd = ['taskset', '-c', str(backend_cpu), *QEMU, '-machine', 'none', '-serial', 'none',
               '-qmp', f'unix:{qmp},server=on,wait=off', '-blockdev',
               f'driver=host_device,node-name=zdev,filename={device},cache.direct=on,cache.no-flush=off,read-only={"off" if writable else "on"}']
        with child(cmd, log, env=env) as proc:
            until(qmp.is_socket, proc)
            with socket.socket(socket.AF_UNIX) as control:
                control.settimeout(8)
                control.connect(str(qmp))
                with control.makefile('rwb', buffering=0) as stream:
                    assert 'QMP' in json.loads(stream.readline())
                    qmp_request(stream, 'qmp_capabilities')
                    qmp_request(stream, 'block-export-add', type='vhost-user-blk', id='vol',
                                writable=writable, **{'node-name': 'zdev', 'writethrough': False,
                                'num-queues': 1, 'logical-block-size': 4096,
                                'addr': {'type': 'unix', 'path': str(sock)}})
                    until(sock.is_socket, proc)
                    yield
                    qmp_request(stream, 'quit')
                    assert proc.wait(timeout=10) == 0, log
        qmp.unlink(missing_ok=True)
        assert not sock.exists(), sock

    def zvol_device(pool):
        id_tool = opts.zfs_sbin.parent / 'lib/udev/zvol_id'
        def select():
            for b in sorted(Path('/sys/class/block').glob('zd*')):
                node = Path('/dev') / b.name
                if not re.fullmatch(r'zd\d+', b.name) or not node.is_block_device():
                    continue
                p = sp.run([id_tool, node], env=env, capture_output=True, text=True, timeout=4)
                if p.returncode == 0 and p.stdout.strip() == pool + '/bench':
                    return node
            return None
        until(select)
        return select()

    def tide(pool, member, rows):
        sock = scratch / 'vol.sock'
        with (rows / 'setup.log').open('x') as log:
            # udev can briefly hold the newly assigned loop node. A lock
            # refusal precedes every media write for pool creation.
            failure = None
            for _ in range(20):
                try:
                    cli('pool', 'create', pool, '--no-mount', '--devices', member,
                        stdout=log, stderr=sp.PIPE, text=True)
                    break
                except sp.CalledProcessError as e:
                    if 'is locked by another holder' not in e.stderr:
                        raise RuntimeError(e.stderr) from e
                    failure = e
                    time.sleep(.1)
            else:
                raise RuntimeError(failure.stderr) from failure
            cli('volume', 'create', pool + '/bench', '--size', str(BYTES), '--devices', member, stdout=log)
        with serve_tide_block(pool, member, sock, rows / 'writer.log'):
            text = boot(sock, 'measure', rows / 'timed.console')
        cli('volume', 'set', pool + '/bench', 'access.readonly=on', '--devices', member)
        with serve_tide_block(pool, member, sock, rows / 'reader.log'):
            boot(sock, 'verify', rows / 'verify.console')
        return text

    def zvol(pool, member, rows):
        live = False
        sock = scratch / 'vol.sock'
        try:
            zfs('zpool', 'create', '-m', 'none', '-o', 'cachefile=none', '-o', 'ashift=12',
                '-O', 'compression=off', '-O', 'checksum=on', pool, member)
            live = True
            # Match TideFS's durable success on each OUT, not writeback until FLUSH.
            zfs('zfs', 'create', '-b', '4096', '-o', 'sync=always', '-s', '-V', str(BYTES), pool + '/bench')
            with (rows / 'properties').open('x') as f:
                zfs('zpool', 'status', '-P', pool, stdout=f)
                zfs('zfs', 'get', '-Hp', '-o', 'property,value',
                    'volsize,volblocksize,readonly,compression,checksum,sync,primarycache', pool + '/bench', stdout=f)
            with qemu_zvol(zvol_device(pool), sock, rows / 'writer.log', True):
                text = boot(sock, 'measure', rows / 'timed.console')
            zfs('zpool', 'export', pool)
            live = False
            zfs('zpool', 'import', '-N', '-o', 'cachefile=none', '-d', member, pool)
            live = True
            with qemu_zvol(zvol_device(pool), sock, rows / 'reader.log', False):
                boot(sock, 'verify', rows / 'verify.console')
            return text
        finally:
            if live:
                zfs('zpool', 'export', pool)

    for i, kind in enumerate(('TideFS', 'OpenZFS') * 3, 1):
        name = f'{i:02d}-{kind.lower()}'
        rows = opts.logs / name
        rows.mkdir()
        with tempfile.TemporaryDirectory(dir=opts.media, prefix=name + '-') as folder:
            member = Path(folder) / 'member'
            with member.open('xb') as f:
                f.truncate(MEMBER_BYTES)
            pool = 'guestcmp' + secrets.token_hex(5)
            loop = Path(sp.check_output(['losetup', '--find', '--show', '--sector-size', '4096',
                                         member], text=True, timeout=8).strip())
            assert re.fullmatch(r'/dev/loop\d+', str(loop)) and loop.is_block_device(), loop
            try:
                text = (tide if kind == 'TideFS' else zvol)(pool, loop, rows)
            finally:
                # Detach only the node just created from this private inode.
                backing = sp.check_output(['losetup', '-j', member], text=True, timeout=8)
                assert backing.startswith(str(loop) + ':'), backing
                sp.run(['losetup', '-d', loop], check=True, timeout=8)
                until(lambda: not sp.check_output(['losetup', '-j', member], timeout=8))
        batch, = re.findall(r'^batch ops=(\d+) elapsed_ns=(\d+) Linux_flushes=(\d+)$', text, re.M)
        assert int(batch[0]) == 4096 and int(batch[2]) == 256, batch
        stats = {op: dict(count=int(n), p50_ns=int(p50), p95_ns=int(p95), p99_ns=int(p99), max_ns=int(m))
                 for op, n, p50, p95, p99, m in re.findall(
                     r'^latency (\w+) count=(\d+) p50_ns=(\d+) p95_ns=(\d+) p99_ns=(\d+) max_ns=(\d+)$', text, re.M)}
        assert {k:v['count'] for k,v in stats.items()} == {'data':4096, 'write':1024, 'read':3072, 'flush':256}
        record = dict(ops_s=1e9 * int(batch[0]) / int(batch[1]), flushes=int(batch[2]), latency=stats)
        report.setdefault(kind, []).append(record)
        print(name, json.dumps(record), flush=True)
    medians = {kind: dict(ops_s=statistics.median(r['ops_s'] for r in results),
                          **{k+'_p95_ns':statistics.median(r['latency'][k]['p95_ns'] for r in results)
                             for k in ('data','write','read','flush')}) for kind, results in report.items()}
    result = dict(runs=report, medians=medians, tide_vs_zfs={k:medians['TideFS'][k]/v for k,v in medians['OpenZFS'].items()})
    (opts.logs / 'results.json').write_text(json.dumps(result, indent=2) + '\n')
    print('MEDIANS', json.dumps(result['medians']), flush=True)
    print('RATIOS', json.dumps(result['tide_vs_zfs']), flush=True)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ('cli','kernel','busybox','media','logs','zfs_sbin'):
        p.add_argument(key, type=lambda s: Path(s).resolve())
    opts = p.parse_args()
    with tempfile.TemporaryDirectory(prefix='guest-zvol-', dir='/dev/shm') as s:
        run(opts, Path(s))


if __name__ == '__main__':
    main()
