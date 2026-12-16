# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""The real Linux virtiofs client for the isolated three-voter process fixture."""
import array
import os
from pathlib import Path
import runpy
import socket
import subprocess as sp
import tempfile
import time

from seed import DATA, require

HERE = Path(__file__).resolve().parent


def run(opts, argv, cut, restore, successor, lost_reply=None, recall=None, retry=None,
        *, before_unknown_edit=None):
    patch = b'persisted by virtiofs'
    expected = (patch + DATA[len(patch):]).ljust(640, b'\0')
    reset = runpy.run_path(str(HERE.parent / 'guest-virtiofs/reset.py'))
    x86 = opts.guest_x86_kvm
    ram_bytes = 768 << 20 if x86 else reset['RAM']
    with tempfile.TemporaryDirectory(prefix='tfs-cluster-fs.', dir='/tmp') as tmp, reset['guest_ram'](ram_bytes) as ram:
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
        sp.run(['cc' if x86 else 'aarch64-linux-gnu-gcc', '-static', '-O2', '-Werror', '-Wall', '-Wextra',
                '-o', tree / 'bin/probe', HERE / 'virtiofs-probe.c'], check=True, timeout=15)
        initrd = reset['archive'](tree, work / 'guest.cpio')
        path = work / 'qemu.sock'
        cmd = (['qemu-system-x86_64', '-machine', 'q35,accel=kvm,memory-backend=ram', '-cpu', 'host'] if x86
               else ['qemu-system-aarch64', '-machine', 'virt,accel=tcg,memory-backend=ram', '-cpu', 'cortex-a57'])
        boot = ('console=ttyS0,115200 quiet nokaslr rdinit=/init panic=-1'
                if x86 else 'console=ttyAMA0 rdinit=/init panic=-1 loglevel=4')
        cmd += ['-m', str(ram_bytes >> 20) + 'M', '-smp', '1', '-nodefaults', '-nic', 'none',
               '-nographic', '-monitor', 'none', '-serial', 'stdio',
               '-object', f'memory-backend-file,id=ram,share=on,size={ram_bytes},mem-path=/proc/{os.getpid()}/fd/{ram}',
               '-kernel', opts.guest_kernel, '-initrd', initrd,
               '-append', boot,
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
                    worker = [opts.cli, *argv, '--vmm-pid', str(vm.pid), '--guest-base',
                              '0' if x86 else str(0x40000000), '--ram-bytes', str(ram_bytes),
                              '--linux-x86-64' if x86 else '--linux-arm64']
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
                        if recall is not None:
                            def check_old_guest():
                                require(vm.poll() is None, 'VMM died before live recall handback')
                                require(wt.wait(timeout=15) == 0 and 'writer returned' in log.read_text(),
                                        'worker did not return after live recall')
                                send('recall')
                                wait('old-writer-attempt', vm)
                                time.sleep(2)
                                require(vm.poll() is None and not any('init-exit=' in line
                                        for line in reset['lines'](console)),
                                        'old guest reported an unexpected completion or died')
                                refused = 'clustered-virtiofs:old-writer-refused' in reset['lines'](console)
                                print('old guest write refused' if refused else
                                      'old guest write did not complete before VM stop', flush=True)
                                vm.kill()
                                vm.wait(timeout=8)
                            recall(expected, check_old_guest)
                            print('cluster virtiofs: live recall returned the drained grant; '
                                  'successor retained exact bytes and old guest made no further edit', flush=True)
                            return

                        if retry is not None:
                            arm, committed, settled = retry
                            arm()
                            send('drop-reply-retry')
                            if before_unknown_edit is not None:
                                before_unknown_edit()
                            wait('unknown-edit', vm, wt)
                            committed()
                            send('retry')
                            wait('exact-retry', vm, wt)
                            settled()
                            send('detach')
                            wait('unmounted', vm)
                            vm.kill()
                            vm.wait(timeout=8)
                            require(wt.wait(timeout=15) == 0 and 'writer returned' in log.read_text(),
                                    'worker did not return after settling the edit')
                            successor(b'Q' + expected[1:])
                            print('cluster virtiofs: guest fsync recovered the exact edit; '
                                  'no extra commit or publication, successor read exact bytes', flush=True)
                            return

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
        successor(expected)
        print('cluster virtiofs: held inode, durable overwrite/resize/rename, minority EIO, '
              'same-guest recovery and exact successor FUSE handback passed', flush=True)
