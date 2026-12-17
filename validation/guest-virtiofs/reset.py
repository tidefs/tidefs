#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Sync through virtiofs, reset the guest, and hand the canonical dataset back."""
import argparse
import array
from contextlib import contextmanager
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import select
import runpy
import shutil
import signal
import socket
import subprocess as sp
import tempfile

HERE = Path(__file__).resolve().parent
helpers = runpy.run_path(str(HERE.parent / 'guest-block/reset.py'))
child, until, lines, qmp_reset = (helpers[k] for k in ('child', 'until', 'lines', 'qmp_reset'))
STOP_REQ, STOP_ACK, ENABLE_REQ, NEW_RING = (helpers[k] for k in (
    'STOP_REQUEST', 'STOP_REPLY', 'QUEUE_ENABLE_REQUEST', 'NEW_RING'))
POOL, MEMBER, DATASET = '11' * 16, '12' * 16, '13' * 16
RAM = 192 << 20
SIZE = 811
PAYLOAD = bytes((i * 29 + 17) % 256 for i in range(SIZE))
EXPECTED = hashlib.sha256(PAYLOAD).hexdigest()
HELD_EXPECTED = hashlib.sha256(bytes([0xcb]) * 64 + PAYLOAD[64:]).hexdigest()
SUCCESSOR_SIZE = 733
SUCCESSOR = hashlib.sha256(bytes((i * 41 + 103) % 256 for i in range(SUCCESSOR_SIZE))).hexdigest()
HOLD = 'guest-block hold-member-write'
RELEASE = 'guest-block release-member-write'
COMMITTED = 'guest-virtiofs hold-after-primary-sync'
BLOCK, LABEL_AREA = 4096, 1 << 20


def sha(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def install(tree, dest, src):
    path = tree / dest
    path.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, path)
    path.chmod(0o755)


def archive(tree, out):
    listing = ['./' + str(p.relative_to(tree)) for p in sorted(tree.rglob('*'))]
    with out.open('xb') as f:
        sp.run(['cpio', '--null', '--quiet', '-o', '-H', 'newc'], cwd=tree,
               input=('\0'.join(listing) + '\0').encode(), stdout=f, check=True)
    sp.run(['gzip', '-1', out], check=True)
    return out.with_suffix('.cpio.gz')


def stage(tree, busybox, init):
    for name in ('dev', 'mnt', 'sys', 'proc'):
        (tree / name).mkdir(parents=True)
    install(tree, 'init', HERE / init)
    install(tree, 'bin/busybox', busybox)
    (tree / 'bin/sh').symlink_to('busybox')


def markers(console, expected):
    seen = [line for line in lines(console) if line.startswith('m4:')]
    if seen != expected:
        raise RuntimeError(f'{console}: expected {expected}, observed {seen}')


def release_write(gate):
    with os.fdopen(os.open(gate, os.O_WRONLY | os.O_NONBLOCK), 'wb') as f:
        f.write(b'x')


def reset_mounted(opts, dir, console, log, vm, wt, qmp, inflight):
    online, ack = 'm4:linux-online', 'm4:file-and-directory-synced'
    until(lambda: ack in lines(console), vm, wt)
    qmp_log = opts.out / 'qmp.log'
    release = None
    if inflight:
        until(lambda: HOLD in lines(log), vm, wt)
        start = len(lines(console))

        def release(control, out):
            until(lambda: ENABLE_REQ in lines(console)[start:], vm, wt)
            if select.select([control], [], [], 0.1)[0] or STOP_ACK in lines(console)[start:]:
                raise RuntimeError('queue acknowledged stop while its write was held')
            print('old queue stop request observed while member write was held', file=out, flush=True)
            release_write(dir / 'hold')

    with qmp_reset(qmp, qmp_log, release):
        until(lambda: lines(console).count(online) == 2, vm)
    markers(console, [online, ack, online])
    if inflight:
        trace = lines(console)[start:]
        stops = [line for line in trace if line in (STOP_REQ, STOP_ACK)]
        if stops != [STOP_REQ, STOP_ACK] * 2 or NEW_RING in trace or lines(log)[:2] != [HOLD, RELEASE]:
            raise RuntimeError('held write did not drain before the old worker stopped')


def cut_after_sync_write(console, log, vm, wt):
    expected = ['m4:linux-online', 'm4:file-and-directory-synced',
                'm4:synchronous-write-returned']
    until(lambda: expected[-1] in lines(console) or
          any(s.startswith('m4:init-exit=') for s in lines(console)), vm, wt)
    markers(console, expected)
    wt.kill()
    if wt.wait(timeout=8) != -signal.SIGKILL:
        raise RuntimeError('old worker did not die after the synchronous write')
    if vm.poll() is None:
        vm.kill()
    vm.wait(timeout=8)
    markers(console, expected)
    if lines(log):
        raise RuntimeError('worker exited orderly with a synchronous descriptor held')
    print('worker killed after synchronous write and readback, before close or explicit sync', flush=True)


def lose_worker(opts, member, console, log, vm, wt):
    start = ['m4:linux-online', 'm4:file-and-directory-synced']
    until(lambda: start[-1] in lines(console), vm, wt)
    before = member.read_bytes()
    (opts.out / 'before.member').write_bytes(before)
    vm.stdin.write(b'go\n')
    vm.stdin.flush()
    hold = COMMITTED if opts.worker_loss == 'committed' else HOLD
    until(lambda: hold in lines(log), vm, wt)
    markers(console, start)
    if lines(log) != [hold] or vm.poll() is not None or wt.poll() is not None:
        raise RuntimeError('write was not held with both old processes alive')
    wt.kill()
    if wt.wait(timeout=8) != -signal.SIGKILL:
        raise RuntimeError('old worker did not die at the write gate')
    if vm.poll() is None:
        vm.kill()
    vm.wait(timeout=8)
    if 'm4:second-write-failed' in lines(console):
        start.append('m4:second-write-failed')  # Linux may report transport loss.
    markers(console, start)
    if lines(log) != [hold]:
        raise RuntimeError('old worker released its gate or returned final cursors')
    after = member.read_bytes()
    (opts.out / 'after.member').write_bytes(after)
    if len(before) != len(after):
        raise RuntimeError('worker loss resized the member')
    end = len(before) - LABEL_AREA
    slots = [base + n * BLOCK for base in (0, end) for n in (1, 2)]

    def roots(data):
        pair = [data[at:at + BLOCK] for at in slots]
        if pair[:2] != pair[2:] or not all(p.startswith(b'TIDEROOT') for p in pair):
            raise RuntimeError('expected matching raw descriptor pairs')
        return pair[:2]

    def generation(root):
        return int.from_bytes(root[56:64], 'little')

    older, current = roots(before), roots(after)
    prior = max(older, key=generation)
    tip = max(current, key=generation)
    if opts.worker_loss == 'payload':
        if before != after:
            raise RuntimeError('write held before payload changed the member')
    else:
        g = generation(prior) + 1
        if generation(tip) != g or tip[72:104] != prior[-32:] or current[1 - g % 2] != prior:
            raise RuntimeError('held primary sync did not publish the exact successor')
        frontier = int.from_bytes(prior[200:208], 'little') + BLOCK
        limit = int.from_bytes(tip[200:208], 'little') + BLOCK
        if not LABEL_AREA <= frontier < limit <= end:
            raise RuntimeError('invalid successor allocation range')
        frames = list(range(frontier, limit, BLOCK))
        want = [slots[g % 2], *frames, slots[2 + g % 2]]
        changed = [at for at in range(0, len(before), BLOCK)
                   if before[at:at + BLOCK] != after[at:at + BLOCK]]
        if changed != want or any(before[at:at + BLOCK] != bytes(BLOCK) or
                                  after[at:at + 8] != b'TIDEFRM\0' for at in frames):
            raise RuntimeError(f'unexpected member changes at worker loss: {changed}, want {want}')
    print(f'worker killed at {hold}; old QEMU gone; raw exact generation {generation(tip)}', flush=True)
    return generation(tip), tip[-32:].hex()


@contextmanager
def guest_ram(size=RAM):
    ram = os.memfd_create('tidefs-virtiofs-reset', os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING)
    try:
        os.ftruncate(ram, size)
        fcntl.fcntl(ram, fcntl.F_ADD_SEALS, fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK)
        yield ram
    finally:
        os.close(ram)


def scrub_ram(ram):
    zero = bytes(1 << 20)
    size = os.fstat(ram).st_size
    for offset in range(0, size, len(zero)):
        part = zero[:size - offset]
        if os.pwrite(ram, part, offset) != len(part):
            raise RuntimeError('short scrub of stopped guest RAM')


def boot_guest(opts, work, member, initrd, tip, action, ram):
    reset = action in ('write', 'inflight')
    loss = action == 'worker-loss'
    sync = action in ('sync', 'dsync')
    edit = reset or loss or sync or action in ('successor', 'successor-original')
    name = action if sync else 'loss' if loss else 'reset' if reset else 'successor' if edit else 'reopen'
    path, qmp = (work / f'{name}.{tag}' for tag in ('sock', 'qmp'))
    console, log = (opts.out / f'{name}.{tag}' for tag in ('console', 'worker'))
    inflight = action == 'inflight'
    mode = 'edit' if edit else 'ro'
    cfg = ['--allow-ops', 'create,write'] if edit else ['--expected-root-digest']
    cmd = ['qemu-system-aarch64', '-machine', 'virt,accel=tcg,memory-backend=ram',
           '-cpu', 'cortex-a57', '-m', '192M', '-smp', '1', '-nodefaults', '-nic', 'none',
           '-nographic', '-monitor', 'none', '-serial', 'stdio',
           '-object', f'memory-backend-file,id=ram,share=on,size={RAM},mem-path=/proc/{os.getpid()}/fd/{ram}',
           '-kernel', opts.guest_kernel, '-initrd', initrd,
           '-append', 'console=ttyAMA0 rdinit=/init panic=-1 loglevel=4',
           '-qmp', f'unix:{qmp},server=on,wait=off', '-chardev', f'socket,id=fs,path={path}',
           '-device', f'vhost-user-fs-pci,chardev=fs,queue-size=16,tag=tidefs-{mode}']
    env = os.environ.copy()
    if inflight:
        cmd += ['-trace', 'enable=vhost_user_write', '-trace', 'enable=vhost_user_read']
    if inflight or loss:
        env.update(LD_PRELOAD=str(work / 'hold-write.so'),
                   TIDEFS_TEST_GUEST_MEMBER=str(member),
                   TIDEFS_TEST_GUEST_WRITE_GATE=str(work / 'hold'))
    if loss and opts.worker_loss == 'committed':
        env['TIDEFS_TEST_GUEST_HOLD_AFTER_COMMIT'] = '1'
    with socket.socket(socket.AF_UNIX) as listen:
        listen.bind(str(path))
        listen.listen(1)
        listen.settimeout(8)
        with child(cmd, console, stdin=sp.PIPE) as vm:
            tx, rx = socket.socketpair(type=socket.SOCK_SEQPACKET)
            with tx, rx, listen.accept()[0] as peer:
                tx.sendmsg([b'TFS1'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                      array.array('i', [peer.fileno(), ram]))])
                worker = [opts.worker, member, POOL, MEMBER, DATASET, str(tip['generation']),
                          str(vm.pid), '0', '0', str(0x40000000), str(RAM), '0', '8',
                          *cfg, tip['root_digest']]
                with child(worker, log, stdin=rx, env=env) as wt:
                    # Only QEMU and the worker keep the connected stream.
                    peer.close()
                    tx.close()
                    rx.close()
                    online = 'm4:linux-online'
                    until(lambda: online in lines(console), vm, wt)
                    vm.stdin.write((action + '\n').encode())
                    vm.stdin.flush()
                    if sync:
                        return cut_after_sync_write(console, log, vm, wt)
                    if loss:
                        return lose_worker(opts, member, console, log, vm, wt)
                    if reset:
                        reset_mounted(opts, work, console, log, vm, wt, qmp, inflight)
                    else:
                        if vm.wait(timeout=25) != 0:
                            raise RuntimeError(f'fresh guest failed: {console}')
                        progress = (['m4:successor-file-and-directory-synced'] if edit
                                    else [f'm4:guest-sha256={opts.expected}'])
                        if action == 'read-successor':
                            progress.append(f'm4:guest-successor-sha256={SUCCESSOR}')
                        markers(console, [online, *progress, 'm4:init-exit=0'])
                    prefix = [HOLD, RELEASE] if inflight else []
                    if wt.wait(timeout=8) != 0 or not re.fullmatch(
                            r'TIDEFS-BASES [0-9]+ [0-9]+', '\n'.join(lines(log)[len(prefix):])):
                        raise RuntimeError(f'worker did not return final cursors: {log}')
                    if reset and vm.poll() is not None:
                        raise RuntimeError('reset guest exited before fenced detach')


def handback(opts, work, member, initial, tip):
    tree = work / 'host'
    stage(tree, opts.host_busybox, 'fuse-handback-init')
    (tree / 'work').mkdir()
    install(tree, 'bin/tidefsctl', opts.cli)
    runtime = runpy.run_path(str(HERE.parent / 'power-cut/run.py'))['elf_runtime_paths']
    for lib in runtime(opts.cli):
        install(tree, lib.relative_to('/'), lib)
    (tree / 'expected').write_text(' '.join((sha(member), opts.expected, str(tip['generation']),
                                           initial['root_digest'], tip['root_digest'],
                                           SUCCESSOR if opts.successor else '-')) + '\n')
    files = work / 'member-fs'
    files.mkdir()
    shutil.copyfile(member, files / 'member')
    disk = work / 'ext4.raw'
    with disk.open('xb') as f:
        f.truncate(32 << 20)
    sp.run(['mkfs.ext4', '-q', '-F', '-d', files, disk], check=True)
    console = opts.out / 'fuse.console'
    cmd = ['qemu-system-x86_64', '-machine', 'q35,accel=kvm', '-cpu', 'host', '-m', '768',
           '-nodefaults', '-no-user-config', '-display', 'none', '-monitor', 'none', '-nic', 'none',
           '-serial', 'stdio', '-kernel', opts.host_kernel,
           '-initrd', archive(tree, work / 'host.cpio'),
           '-append', 'console=ttyS0 rdinit=/init panic=-1 loglevel=3',
           '-drive', f'if=none,id=member,format=raw,file={disk},readonly=on',
           '-device', 'virtio-blk-pci,drive=member,serial=tfs-vf-handback']
    with child(cmd, console) as vm:
        if vm.wait(timeout=30) != 0:
            raise RuntimeError(f'FUSE VM failed: {console}')
    progress = [f'm4:fuse-successor-sha256={SUCCESSOR}'] if opts.successor else []
    markers(console, ['m4:fuse-stale-refused', f'm4:fuse-sha256={opts.expected}',
                      *progress, 'm4:fuse-detached', 'm4:fuse-exit=0'])


def run(opts, work):
    tree = work / 'guest'
    stage(tree, opts.guest_busybox, 'reset-init')
    if opts.guest_virtiofs:
        install(tree, 'virtiofs.ko', opts.guest_virtiofs)
    sp.run([os.environ.get('GUEST_CC', 'aarch64-linux-gnu-gcc'), '-std=c11', '-O2', '-static',
            '-Wall', '-Wextra', '-Werror', HERE / 'reset.c', '-o', tree / 'bin/probe'], check=True)
    initrd = archive(tree, work / 'guest.cpio')
    if opts.inflight or opts.worker_loss:
        os.mkfifo(work / 'hold', 0o600)
        sp.run(['cc', '-shared', '-fPIC', '-Wextra', '-Wall', '-Werror',
                HERE.parent / 'guest-block/hold-write.c', '-ldl', '-o', work / 'hold-write.so'], check=True)
    member = opts.out / 'member'
    common = ['--canonical-member', MEMBER, '--devices', member]
    sp.run([opts.cli, 'pool', 'create', POOL, *common, '--file-devices', '--member-bytes', '8388608'], check=True, timeout=15)
    sp.run([opts.cli, 'filesystem', 'create', f'{POOL}/{DATASET}', *common], check=True, timeout=15)

    def status(name):
        info = sp.check_output([opts.cli, 'pool', 'status', POOL, *common, '--json'], timeout=8)
        (opts.out / f'{name}.json').write_bytes(info)
        return json.loads(info)

    def require_tip(tip, minimum, names, size):
        # Session shutdown may publish metadata; don't pin an exact generation count.
        observed = [(d['dataset_id'], d['filesystem_names'], d['filesystem_logical_bytes'])
                    for d in tip['datasets']]
        if (tip['generation'] < minimum or not tip['root_copies_match']
                or observed != [(DATASET, names, size)]):
            raise RuntimeError('unexpected recovered namespace or root history')

    initial = status('initial')
    with guest_ram() as ram:
        action = opts.sync_write or ('worker-loss' if opts.worker_loss else 'inflight' if opts.inflight else 'write')
        cut = boot_guest(opts, work, member, initrd, initial, action, ram)
        tip = status('recovered')
        require_tip(tip, initial['generation'] + 3, 1, SIZE)
        if cut is not None and (tip['generation'], tip['root_digest']) != cut:
            raise RuntimeError('pool status disagreed with the exact root at worker loss')
        if opts.successor:
            # Both old processes have exited before scrubbing and reassigning the same memfd.
            scrub_ram(ram)
            action = 'successor-original' if opts.worker_loss == 'payload' else 'successor'
            boot_guest(opts, work, member, initrd, tip, action, ram)
            after = status('successor')
            require_tip(after, tip['generation'] + 3, 2, SIZE + SUCCESSOR_SIZE)
            tip = after
            print('replacement guest synced a new file using the same scrubbed RAM', flush=True)
    before = sha(member)
    with guest_ram() as ram:
        boot_guest(opts, work, member, initrd, tip, 'read-successor' if opts.successor else 'read', ram)
    handback(opts, work, member, initial, tip)
    if sha(member) != before or status('final') != tip:
        raise RuntimeError('read-only attachments changed the recovered member')
    inputs = [opts.cli, opts.worker, opts.guest_kernel, opts.guest_busybox,
              opts.host_kernel, opts.host_busybox]
    if opts.guest_virtiofs:
        inputs.append(opts.guest_virtiofs)
    with (opts.out / 'sha256.txt').open('x') as out:
        for path in [*inputs, *sorted(opts.out.iterdir())]:
            if path != opts.out / 'sha256.txt':
                print(f'{sha(path)}  {path}', file=out)
    print('virtiofs sync, worker exit, fresh guest read and pinned FUSE reopen passed')


def main():
    p = argparse.ArgumentParser(description=__doc__)
    file = lambda s: Path(s).resolve()
    for arg in ('cli', 'worker', 'guest_kernel', 'guest_busybox', 'host_kernel', 'host_busybox', 'out'):
        p.add_argument(arg, type=file)
    p.add_argument('--guest-virtiofs', type=file, metavar='MODULE', help='matching uncompressed virtiofs module')
    p.add_argument('--scratch', type=file, default=Path('/dev/shm'), help='work directory parent (not backing media)')
    cuts = p.add_mutually_exclusive_group()
    cuts.add_argument('--inflight', action='store_true', help='hold a second write while QEMU stops the queues')
    cuts.add_argument('--worker-loss', choices=('payload', 'committed'),
                      help='kill the worker before writing the payload or after syncing the primary root')
    p.add_argument('--successor', action='store_true',
                   help='reuse scrubbed RAM for a new writable guest after --inflight or --worker-loss')
    cuts.add_argument('--sync-write', choices=('dsync', 'sync'),
                      help='kill the worker after a synchronous write returns, before close or explicit sync')
    opts = p.parse_args()
    if opts.successor and not (opts.inflight or opts.worker_loss):
        p.error('--successor requires --inflight or --worker-loss')
    opts.expected = HELD_EXPECTED if opts.inflight or opts.worker_loss == 'committed' or opts.sync_write else EXPECTED
    opts.out.mkdir(mode=0o700)
    with tempfile.TemporaryDirectory(prefix='tfs-vf.', dir=opts.scratch) as work:
        run(opts, Path(work))


if __name__ == '__main__':
    main()
