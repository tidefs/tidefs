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

from manager import enroll, receive
from storage import manager, provision, refused, require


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
    # Keep Ethernet connected. A closed control stream does not certify
    # drain; even after both processes exit a restart must refuse service.
    for kind in ('file', 'block'):
        with ExitStack() as stack:
            directory = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            selection, root, _ = provision(cli, directory, kind == 'file')
            history = directory / 'history'
            enroll(history, selection, 0)
            wire, ethernet = socket.socketpair(type=socket.SOCK_SEQPACKET)
            card, local = socket.socketpair()
            for sock in (wire, ethernet, card, local):
                stack.enter_context(sock)
            card.settimeout(120)
            wrong_name = dict(selection, pool_name='different-pool')
            refused(peer, history, wrong_name, root, b'devices belong to Pool', ethernet)
            wrong = dict(selection, attachment=selection['attachment'] + 1)
            refused(peer, history, wrong, root, b'mismatched attachment history', ethernet)
            with manager(peer, history, selection, root, local, ethernet) as (child, report, errors):
                local.close()
                receive(card, 77)
                refused(peer, history, selection, root, b'attachment already managed', ethernet)
                card.close()
                require(child.wait(timeout=120) != 0 and not report.recv(1), 'unexpected clean return')
                errors.seek(0)
                require(b'card disconnected before handback' in errors.read(), 'wrong disconnect error')
            refused(peer, history, selection, root, b'unresolved attachment handback', ethernet)
            history.write_bytes(history.read_bytes()[:-1])
            refused(peer, history, selection, root, b'damaged or mismatched', ethernet)
            exhausted = directory / 'exhausted'
            enroll(exhausted, selection, (1 << 64) - 1)
            refused(peer, exhausted, selection, root, b'sessions exhausted', ethernet)
            print(f'PASSED {kind} disconnect, concurrent, unresolved and invalid restart refusal', flush=True)


def launch_guest(stack, launch, kernel, initrd, blk_vm, fs_vm, cmdline='', guest_input=sp.DEVNULL):
    serial = stack.enter_context(tempfile.TemporaryFile())
    vm = launch(['qemu-system-x86_64', '-machine', 'pc,accel=kvm,memory-backend=ram',
                 '-object', 'memory-backend-memfd,id=ram,share=on,size=256M',
                 '-cpu', 'host', '-smp', '1', '-m', '256M', '-nodefaults', '-no-user-config',
                 '-no-reboot', '-display', 'none', '-monitor', 'none', '-serial', 'stdio',
                 '-nic', 'none', '-kernel', kernel, '-initrd', initrd,
                 '-append', 'console=ttyS0 rdinit=/init panic=-1 loglevel=4' + cmdline,
                 '-device', f'x-pci-proxy-dev,addr=04.0,multifunction=on,fd={blk_vm.fileno()}',
                 '-device', f'x-pci-proxy-dev,addr=04.1,fd={fs_vm.fileno()}'],
                pass_fds=(fs_vm.fileno(), blk_vm.fileno()), stdin=guest_input, stdout=serial)
    return vm, serial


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
        vm, serial = launch_guest(stack, launch, kernel, initrd, blk_vm, fs_vm)
        for sock in sockets:
            sock.close()
        # Format, copy and remount run on the same cycle model as the
        # raw-sector and directory workloads, including all metadata I/O.
        deadline = time.monotonic() + 2700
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
