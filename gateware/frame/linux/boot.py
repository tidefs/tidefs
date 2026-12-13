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
from pathlib import Path

from storage import receive


def stop(child):
    if child.poll() is not None:
        return
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    child.wait()


def manager_command(stack, peer, cli, kind):
    directory = stack.enter_context(tempfile.TemporaryDirectory())
    return [sys.executable, '-B', Path(__file__).with_name('storage.py'), peer, cli, directory, kind]


def disconnect(peer, cli):
    # Keep the MAC connected. Management EOF alone must refuse handback.
    for kind in ('file', 'block'):
        with ExitStack() as stack:
            wire, ethernet = socket.socketpair(type=socket.SOCK_SEQPACKET)
            manager, local = socket.socketpair()
            for sock in (wire, ethernet, manager, local):
                stack.enter_context(sock)
            child = sp.Popen(manager_command(stack, peer, cli, kind), stdin=ethernet, stdout=local,
                             stderr=sp.PIPE, start_new_session=True)
            stack.callback(stop, child)
            local.close()
            manager.settimeout(120)
            if len(receive(manager, 69)) != 69:
                _, errors = child.communicate(timeout=120)
                sys.stderr.buffer.write(errors)
                raise SystemExit(f'{kind}: no grant before disconnect')
            manager.close()
            _, errors = child.communicate(timeout=120)
            if not child.returncode or b'card disconnected before handback' not in errors:
                sys.stderr.buffer.write(errors)
                raise SystemExit(f'{kind}: disconnect not refused')
            print(f'PASSED {kind} disconnect refused before handback', flush=True)


def boot(kernel, initrd, card, peer, cli, *links):
    if links and len(links) != 4:
        raise SystemExit('expected four private TAP descriptors or none')
    with ExitStack() as stack:
        def launch(args, **kw):
            child = sp.Popen(args, start_new_session=True, **kw)
            stack.callback(stop, child)
            return child

        blk, blk_vm = socket.socketpair()
        fs, fs_vm = socket.socketpair()
        block_owner, block_control = socket.socketpair()
        file_owner, file_control = socket.socketpair()
        if links:
            # Supervisor-provisioned TAP pairs without packet or vnet headers.
            net, disk, files, mount = [os.fdopen(int(fd), 'r+b', buffering=0, closefd=False) for fd in links]
        else:
            net, disk = socket.socketpair(type=socket.SOCK_SEQPACKET)
            files, mount = socket.socketpair(type=socket.SOCK_SEQPACKET)
        sockets = (blk, blk_vm, fs, fs_vm, block_owner, block_control, file_owner, file_control,
                   net, disk, files, mount)
        for sock in sockets:
            stack.enter_context(sock)
        volume = launch(manager_command(stack, peer, cli, 'block'), stdin=disk, stdout=block_owner)
        filesystem = launch(manager_command(stack, peer, cli, 'file'), stdin=mount, stdout=file_owner)
        fds = tuple(sock.fileno() for sock in (blk, fs, net, files, block_control, file_control))
        board = launch([card, *map(str, fds)], stdin=sp.DEVNULL, pass_fds=fds)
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
        children = (board, volume, filesystem, vm)
        try:
            while any(p.poll() is None for p in children):
                for p in children:
                    if p.poll():
                        raise SystemExit(f'{p.args[0]} exited {p.returncode}')
                if time.monotonic() > deadline:
                    raise SystemExit('Linux card test timed out')
                time.sleep(0.1)
            if any(p.returncode for p in children):
                raise SystemExit('guest, card or storage owner failed')
        finally:
            log = os.pread(serial.fileno(), 1 << 20, 0)
            sys.stdout.buffer.write(log)
        if b'PASSED Linux virtio-blk and virtio-fs' not in log.splitlines():
            raise SystemExit('guest did not confirm both operations')


if __name__ == '__main__':
    if sys.argv[1:2] == ['--disconnect']:
        disconnect(*sys.argv[2:])
    else:
        boot(*sys.argv[1:])
