# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""The real ARM64 virtiofs client for the isolated three-voter process fixture."""
import array
import os
from pathlib import Path
import runpy
import socket
import subprocess as sp
import tempfile

from seed import DATA, require

HERE = Path(__file__).resolve().parent


def run(opts, argv, cut, restore, successor, lost_reply=None):
    reset = runpy.run_path(str(HERE.parent / 'guest-virtiofs/reset.py'))
    with tempfile.TemporaryDirectory(prefix='tfs-cluster-fs.', dir='/tmp') as tmp, reset['guest_ram']() as ram:
        work = Path(tmp)
        tree = work / 'initrd'
        for name in ('dev', 'mnt', 'sys', 'proc'):
            (tree / name).mkdir(parents=True)
        install = reset['install']
        install(tree, 'init', HERE / 'virtiofs-init')
        install(tree, 'bin/busybox', opts.guest_busybox)
        (tree / 'bin/sh').symlink_to('busybox')
        if opts.guest_module:
            install(tree, 'virtiofs.ko', opts.guest_module)
        sp.run(['aarch64-linux-gnu-gcc', '-static', '-O2', '-Werror', '-Wall', '-Wextra',
                '-o', tree / 'bin/probe', HERE / 'virtiofs-probe.c'], check=True, timeout=15)
        initrd = reset['archive'](tree, work / 'guest.cpio')
        ram_bytes = reset['RAM']
        path = work / 'qemu.sock'
        cmd = ['qemu-system-aarch64', '-machine', 'virt,accel=tcg,memory-backend=ram',
               '-cpu', 'cortex-a57', '-m', '192M', '-smp', '1', '-nodefaults', '-nic', 'none',
               '-nographic', '-monitor', 'none', '-serial', 'stdio',
               '-object', f'memory-backend-file,id=ram,share=on,size={ram_bytes},mem-path=/proc/{os.getpid()}/fd/{ram}',
               '-kernel', opts.guest_kernel, '-initrd', initrd,
               '-append', 'console=ttyAMA0 rdinit=/init panic=-1 loglevel=4',
               '-chardev', f'socket,id=fs,path={path}',
               '-device', 'vhost-user-fs-pci,chardev=fs,queue-size=16,tag=tidefs-cluster']
        console, log = (opts.work / f'guest.{kind}' for kind in ('console', 'worker'))
        with socket.socket(socket.AF_UNIX) as listen:
            listen.bind(str(path))
            listen.listen(1)
            listen.settimeout(8)
            with reset['child'](cmd, console, stdin=sp.PIPE) as vm:
                tx, rx = socket.socketpair(type=socket.SOCK_SEQPACKET)
                with tx, rx, listen.accept()[0] as peer:
                    tx.sendmsg([b'TFS1'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                          array.array('i', [peer.fileno(), ram]))])
                    worker = [opts.cli, *argv, '--vmm-pid', str(vm.pid), '--guest-base', str(0x40000000),
                              '--ram-bytes', str(ram_bytes), '--linux-arm64']
                    with reset['child'](worker, log, stdin=rx) as wt:
                        peer.close()
                        tx.close()
                        rx.close()

                        def wait(marker, *children):
                            reset['until'](lambda: f'clustered-virtiofs:{marker}' in reset['lines'](console),
                                           *children)

                        def send(action):
                            vm.stdin.write((action + '\n').encode())
                            vm.stdin.flush()

                        wait('committed', vm, wt)
                        if lost_reply is not None:
                            arm, verify = lost_reply
                            arm()
                            send('drop-reply')
                            wait('unknown-edit', vm, wt)
                            vm.kill()
                            vm.wait(timeout=8)
                            require(wt.wait(timeout=15) != 0 and 'writer returned' not in log.read_text()
                                    and 'operation would block' in log.read_text().lower(),
                                    'worker did not refuse return of an unresolved edit')
                            verify()
                            return

                        cut()
                        send('minority')
                        wait('minority-refused', vm, wt)
                        restore()
                        send('majority')
                        wait('recovered', vm, wt)
                        wait('unmounted', vm)
                        # QEMU holds the device socket beyond the Linux mount.
                        # Stop it, then require a completed authority handback.
                        vm.kill()
                        vm.wait(timeout=8)
                        require(wt.wait(timeout=15) == 0 and 'writer returned' in log.read_text(),
                                'guest worker did not return its grant after teardown')
        patch = b'persisted by virtiofs'
        successor((patch + DATA[len(patch):]).ljust(640, b'\0'))
        print('cluster virtiofs: held inode, durable overwrite/resize/rename, minority EIO, '
              'same-guest recovery and exact successor FUSE handback passed', flush=True)
