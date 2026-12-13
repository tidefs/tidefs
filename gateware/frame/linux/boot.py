# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Boot one diskless KVM guest on the two functions of the Verilated card."""

import os
import signal
import socket
import subprocess as sp
import sys
import tempfile
import time
from contextlib import ExitStack


def stop(child):
    if child.poll() is not None:
        return
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    child.wait()


def boot(kernel, initrd, card, peer):
    with ExitStack() as stack:
        def launch(args, **kw):
            child = sp.Popen(args, start_new_session=True, **kw)
            stack.callback(stop, child)
            return child

        blk, blk_vm = socket.socketpair()
        fs, fs_vm = socket.socketpair()
        owner, wire = socket.socketpair()
        sockets = (blk, blk_vm, fs, fs_vm, owner, wire)
        for sock in sockets:
            stack.enter_context(sock)
        storage = launch([peer, '--linux'], stdin=owner, stdout=owner)
        board = launch([card, str(blk.fileno()), str(fs.fileno())], stdin=wire, stdout=wire,
                       pass_fds=(blk.fileno(), fs.fileno()))
        serial = stack.enter_context(tempfile.TemporaryFile())
        vm = launch(['qemu-system-x86_64', '-machine', 'pc,accel=kvm,memory-backend=ram',
                     '-object', 'memory-backend-memfd,id=ram,share=on,size=256M',
                     '-cpu', 'host', '-smp', '1', '-m', '256M', '-nodefaults', '-no-user-config',
                     '-no-reboot', '-display', 'none', '-monitor', 'none', '-serial', 'stdio',
                     '-nic', 'none', '-kernel', kernel, '-initrd', initrd,
                     '-append', 'console=ttyS0 rdinit=/init panic=-1 loglevel=4',
                     '-device', f'x-pci-proxy-dev,addr=04.0,multifunction=on,fd={blk_vm.fileno()}',
                     '-device', f'x-pci-proxy-dev,addr=04.1,fd={fs_vm.fileno()}'],
                    pass_fds=(fs_vm.fileno(), blk_vm.fileno()), stdin=sp.DEVNULL, stdout=serial)
        for sock in sockets:
            sock.close()
        # The full directory workload crosses the cycle model for each
        # lookup, including revalidation on both sides of a rename.
        deadline = time.monotonic() + 1800
        try:
            while any(p.poll() is None for p in (vm, board, storage)):
                for p in (board, storage, vm):
                    if p.poll():
                        raise SystemExit(f'{p.args[0]} exited {p.returncode}')
                if time.monotonic() > deadline:
                    raise SystemExit('Linux card test timed out')
                time.sleep(0.1)
            if any(p.returncode for p in (vm, board, storage)):
                raise SystemExit('guest, card or storage owner failed')
        finally:
            log = os.pread(serial.fileno(), 1 << 20, 0)
            sys.stdout.buffer.write(log)
        if b'PASSED Linux virtio-blk and virtio-fs' not in log.splitlines():
            raise SystemExit('guest did not confirm both operations')


if __name__ == '__main__':
    boot(*sys.argv[1:])
