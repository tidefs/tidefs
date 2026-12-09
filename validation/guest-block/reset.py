#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Flush a canonical volume through vhost-user-blk, reset Linux and reopen it."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import runpy
import select
import shutil
import socket
import subprocess as sp
import tempfile
import time

POOL = '07' * 16
MEMBER = '08' * 16
VOLUME = '04' * 16
BYTES = 131072
QUEUE_ENABLE_REQUEST = 'vhost_user_write req:18 flags:0x1'
STOP_REQUEST = 'vhost_user_write req:11 flags:0x1'
STOP_REPLY = 'vhost_user_read req:11 flags:0x5'
NEW_RING = 'vhost_user_write req:9 flags:0x1'


@contextmanager
def child(argv, log, **kwargs):
    with log.open('xb') as f, sp.Popen(argv, stdout=f, stderr=sp.STDOUT, **kwargs) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=8)


def until(check, *children):
    end = time.monotonic() + 30
    while time.monotonic() < end:
        if check():
            return
        for proc in children:
            if proc.poll() is not None:
                raise RuntimeError(f'{proc.args[0]} exited ({proc.returncode}) before expected event')
        time.sleep(0.03)
    raise RuntimeError('timed out waiting for expected event; check console and owner log')


def lines(path):
    return path.read_text(errors='replace').splitlines()


@contextmanager
def qmp_reset(qmp, log, release):
    with socket.socket(socket.AF_UNIX) as control, log.open('x') as out:
        control.settimeout(8)
        control.connect(str(qmp))
        with control.makefile('rwb', buffering=0) as stream:
            def recv():
                row = json.loads(stream.readline())
                print(json.dumps(row), file=out, flush=True)
                if 'error' in row:
                    raise RuntimeError(f'QMP refused command: {row}')
                return row

            def send(command):
                stream.write(json.dumps({'execute': command}).encode() + b'\n')

            if 'QMP' not in recv():
                raise RuntimeError('missing QMP greeting')
            send('qmp_capabilities')
            if 'return' not in recv():
                raise RuntimeError('QMP capability negotiation failed')
            send('system_reset')
            if release is not None:
                release(control, out)
            seen = set()
            for _ in range(16):
                event = recv()
                if 'return' in event:
                    seen.add('return')
                if event.get('event') == 'RESET' and event['data'].get('guest') is False:
                    seen.add('reset')
                if seen == {'return', 'reset'}:
                    break
            else:
                raise RuntimeError('system_reset did not return and send RESET')
            yield lambda: send('quit')


def handback(opts, scratch, member, tip, digest):
    """Boot an isolated Linux host; it has ublk, but the development VM need not."""
    here = Path(__file__).resolve().parent
    dst = opts.artifacts
    with member.open('rb') as f:
        diskhash = hashlib.file_digest(f, 'sha256').hexdigest()
    fs = scratch / 'handback-fs'
    fs.mkdir()
    shutil.copyfile(member, fs / 'member')
    disk = scratch / 'handback.raw'
    with disk.open('xb') as f:
        f.truncate(32 << 20)
    sp.run(['mkfs.ext4', '-q', '-F', '-d', fs, disk], check=True)
    out = scratch / 'handback-tree'
    out.mkdir()
    for name in ('bin', 'dev', 'sys', 'proc', 'work'):
        (out / name).mkdir()
    files = [(here / 'handback-init', 'init'), (opts.cli, 'bin/tidefsctl'),
             (opts.busybox, 'bin/busybox')]
    if isinstance(opts.handback_ublk, Path):
        files.append((opts.handback_ublk, 'ublk.ko'))
    runtime = runpy.run_path(str(here.parent / 'power-cut/run.py'))['elf_runtime_paths']
    files.extend((lib, lib.relative_to('/')) for lib in runtime(opts.cli))
    for src, name in files:
        dest = out / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dest)
        dest.chmod(0o755)
    (out / 'bin/sh').symlink_to('busybox')
    (out / 'handoff').write_text(f'{POOL} {MEMBER} {VOLUME} {tip["generation"]} '
                                 f'{tip["root_digest"]} {BYTES} {diskhash}\n')
    names = ['./' + str(p.relative_to(out)) for p in sorted(out.rglob('*'))]
    archive = scratch / 'handback.cpio'
    with archive.open('xb') as f:
        sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=out,
               input=('\0'.join(names) + '\0').encode(), stdout=f, check=True)
    sp.run(['gzip', '-1', archive], check=True)
    argv = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-m', '768',
            '-nodefaults', '-no-user-config', '-display', 'none', '-monitor', 'none', '-nic', 'none',
            '-serial', 'stdio', '-no-reboot', '-kernel', opts.kernel, '-initrd', f'{archive}.gz',
            '-append', 'console=ttyS0 rdinit=/init panic=-1 loglevel=3',
            '-drive', f'if=none,id=member,format=raw,file={disk},readonly=on',
            '-device', 'virtio-blk-pci,drive=member,serial=tidefs-handoff']
    console = dst / 'handback.console'
    with child(argv, console) as guest:
        if guest.wait(timeout=55) != 0:
            raise RuntimeError('ublk handback VM failed; check handback.console')
    markers = [line for line in lines(console) if line.startswith('guest-block handback-')]
    expected = ['guest-block handback-stale-refused', f'guest-block handback-sha256={digest}',
                'guest-block handback-detached', 'guest-block handback-exit=0']
    if markers != expected:
        raise RuntimeError(f'wrong ublk handback history: {markers}; check handback.console')
    print('host ublk recovered the exact volume and refused a stale root')


def run(opts, scratch):
    dst = opts.artifacts
    here = Path(__file__).resolve().parent
    member = dst / 'member'; writer = scratch / 'writer'; reader = scratch / 'reader'
    qmp = scratch / 'qmp'; probe = scratch / 'reset-probe'; initrd = scratch / 'guest.cpio.gz'
    sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-static',
            here / 'reset.c', '-o', probe], check=True)
    with initrd.open('xb') as out:
        sp.run([here / 'mkinitrd.sh', opts.busybox], stdout=out, check=True,
               env={**os.environ, 'TMPDIR': str(scratch), 'TIDEFS_TEST_GUEST_RESET': str(probe)})

    cli = [opts.cli]
    common = ['--canonical-member', MEMBER, '--devices', member]
    sp.run([*cli, 'pool', 'create', POOL, *common, '--file-devices', '--member-bytes', '8388608'], check=True)
    sp.run([*cli, 'volume', 'create', f'{POOL}/{VOLUME}', *common, '--size', str(BYTES)], check=True)

    def status():
        return json.loads(sp.check_output([*cli, 'pool', 'status', POOL, *common, '--json']))

    def export(mode, path, tip):
        return [*cli, 'block', 'guest-' + mode, f'{POOL}/{VOLUME}', '--canonical-member', MEMBER,
                '--device', member, '--socket', path, '--minimum-generation', str(tip['generation']),
                '--expected-root-digest', tip['root_digest']]

    def boot(path, mode):
        qemu = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm,memory-backend=ram', '-cpu', 'host',
                '-nodefaults', '-no-user-config', '-m', '256M',
                '-object', 'memory-backend-memfd,id=ram,size=256M,share=on', '-display', 'none',
                '-monitor', 'none', '-nic', 'none', '-serial', 'stdio', '-kernel', opts.kernel,
                '-initrd', initrd, '-append', f'console=ttyS0 rdinit=/init panic=-1 loglevel=3 tidefs_probe={mode}',
                '-chardev', f'socket,id=tide,path={path}', '-device',
                'vhost-user-blk-pci,chardev=tide,num-queues=1,queue-size=128,disable-legacy=on']
        if not mode.startswith('reset'):
            return [*qemu, '-no-reboot']
        if opts.inflight:
            qemu += ['-trace', 'enable=vhost_user_write', '-trace', 'enable=vhost_user_read']
        return [*qemu, '-qmp', f'unix:{qmp},server=on,wait=off']

    owner_env = os.environ.copy()
    writer_log = dst / 'writer.log'
    if opts.inflight:
        gate = scratch / 'hold'
        os.mkfifo(gate)
        shim = scratch / 'hold-write.so'
        sp.run(['cc', '-shared', '-fPIC', '-Wextra', '-Wall', '-Werror',
                here / 'hold-write.c', '-ldl', '-o', shim], check=True)
        owner_env.update(LD_PRELOAD=str(shim), TIDEFS_TEST_GUEST_MEMBER=str(member),
                         TIDEFS_TEST_GUEST_WRITE_GATE=str(gate))
    initial = status()
    console = dst / 'reset.console'
    with child(export('writable', writer, initial), writer_log, env=owner_env) as owner:
        until(writer.is_socket, owner)
        with child(boot(writer, 'reset-inflight' if opts.inflight else 'reset'), console) as guest:
            flushed = 'guest-block reset-flush-acked'
            recovered = 'guest-block reset-read-exact'
            successor = 'guest-block reset-successor-flush-acked'
            until(lambda: flushed in lines(console), guest, owner)
            if any(marker in lines(console) for marker in (recovered, successor)):
                raise RuntimeError('unexpected successor activity before reset')
            conflict = scratch / 'contender'
            result = sp.run(export('writable', conflict, initial), capture_output=True, timeout=8)
            (dst / 'contender.log').write_bytes(result.stdout + result.stderr)
            if result.returncode == 0 or conflict.exists() or b'MemberBusy' not in result.stderr:
                raise RuntimeError('another writer was not refused by live custody')
            release = None
            if opts.inflight:
                until(lambda: 'guest-block hold-member-write' in lines(writer_log), guest, owner)
                before_reset = len(lines(console))

                def release(control, out):
                    # No queue control takes place after the initial Linux boot
                    # until system_reset causes its old queue to be disabled.
                    until(lambda: QUEUE_ENABLE_REQUEST in lines(console)[before_reset:], guest, owner)
                    before_release = lines(console)[before_reset:]
                    if (STOP_REPLY in before_release or NEW_RING in before_release
                            or select.select([control], [], [], 0.1)[0]):
                        raise RuntimeError('reset or rebind progressed with the old write still held')
                    print('old queue disable request observed while member write held', file=out, flush=True)
                    with os.fdopen(os.open(gate, os.O_WRONLY | os.O_NONBLOCK), 'wb') as f:
                        f.write(b'x')

            with qmp_reset(qmp, dst / 'qmp.log', release) as quit_guest:
                until(lambda: successor in lines(console), guest, owner)
                history = lines(console)
                if opts.inflight:
                    stop = history.index(STOP_REQUEST, before_reset)
                    reply = history.index(STOP_REPLY, stop + 1)
                    rebind = history.index(NEW_RING, reply + 1)
                    if (history.index(NEW_RING, before_reset) != rebind
                            or rebind >= history.index(recovered)
                            or any(line.startswith('guest-block unexpected-second-reply=') for line in history)
                            or lines(writer_log) != ['guest-block hold-member-write', 'guest-block release-member-write']):
                        raise RuntimeError('old request was not drained before the replacement ring')
                markers = [line for line in history if line.startswith('guest-block reset-')]
                if markers != [flushed, recovered, successor]:
                    raise RuntimeError(f'wrong reset history: {markers}')
                quit_guest()
                if guest.wait(timeout=8) != 0:
                    raise RuntimeError('QEMU did not exit after quit')
        if owner.wait(timeout=8) != 0 or writer.exists():
            raise RuntimeError('old backend did not exit and release its socket')

    tip = status()
    publications = 1 + 2 + int(opts.inflight)  # takeover, two flushed writes, optional drained write
    if tip['generation'] != initial['generation'] + publications or not tip['root_copies_match']:
        raise RuntimeError('takeover and guest writes published an unexpected number of generations')
    expected = bytearray(BYTES)
    expected[8192:12288] = bytes((i * 29 + 23) % 251 for i in range(4096))
    if opts.inflight:
        expected[16384:20480] = bytes([0xcb]) * 4096
    expected[24576:28672] = bytes([0x7d]) * 4096
    digest = hashlib.sha256(expected).hexdigest()
    with child(export('read-only', reader, tip), dst / 'reader.log') as owner:
        until(reader.is_socket, owner)
        with child(boot(reader, 'read-only'), dst / 'reopen.console') as guest:
            if guest.wait(timeout=30) != 0:
                raise RuntimeError('read-only guest exited unsuccessfully')
        if owner.wait(timeout=8) != 0 or reader.exists():
            raise RuntimeError('fresh read-only backend did not clean up')
    observed = lines(dst / 'reopen.console')
    for phase in ('before', 'after'):
        scans = [s for s in observed if s.startswith(f'guest-block {phase} ')]
        if (len(scans) != 1 or f' sha256={digest} ' not in scans[0]
                or ' sectors=256 block=4096 ro=1 ' not in scans[0]):
            raise RuntimeError(f'wrong full-disk result for fresh attachment: {scans}')
    if observed.count('guest-block unbound') != 1 or observed.count('guest-block probe exit=0') != 1:
        raise RuntimeError('fresh guest did not finish its read and driver rebind')
    if status() != tip:
        raise RuntimeError('read-only attachment changed the committed member status')
    inputs = [opts.cli, opts.kernel, opts.busybox, console, dst / 'reopen.console',
              dst / 'qmp.log', dst / 'contender.log', writer_log, member]
    if opts.handback_ublk is not None:
        handback(opts, scratch, member, tip, digest)
        inputs.append(dst / 'handback.console')
        if isinstance(opts.handback_ublk, Path):
            inputs.append(opts.handback_ublk)
    with (dst / 'sha256.txt').open('x') as out:
        for path in inputs:
            with path.open('rb') as f:
                print(hashlib.file_digest(f, 'sha256').hexdigest(), path, file=out)
    print('guest flush, system reset, successor flush, writer custody and exact fresh attachment passed')


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ('cli', 'kernel', 'busybox', 'artifacts'):
        p.add_argument(key, type=lambda s: Path(s).resolve())
    p.add_argument('--inflight', action='store_true', help='hold a second guest write across queue stop initiation')
    p.add_argument('--handback-ublk', type=lambda s: s if s == 'builtin' else Path(s).resolve(),
                   help="also verify through host ublk: matching module file or 'builtin'")
    opts = p.parse_args()
    os.umask(0o077)
    opts.artifacts.mkdir(mode=0o700)
    # Hold the member on the caller's admitted filesystem. Keep disposable
    # initramfs files and short UNIX socket paths separate.
    with tempfile.TemporaryDirectory(prefix='guest-reset-', dir='/dev/shm') as tmp:
        run(opts, Path(tmp))


if __name__ == '__main__':
    main()
