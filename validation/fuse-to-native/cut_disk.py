# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One disposable QEMU disk: stop before a marked canonical descriptor write."""
import os
import queue
import selectors
import signal
import socket
import struct
import subprocess as sp
import threading
import time

BLOCK = 4096
LABEL_AREA = 1024 * 1024
ROOT_MAGIC = b'TIDEROOT'
REQUEST = struct.Struct('>IHH8sQI')


def receive(stream, layout):
    return struct.unpack(layout, stream.read(struct.calcsize(layout)))


def serve(client, fd, arm, target, events, stop):
    """The Unix socket is private. Honor every advertised flush and FUA."""
    with client.makefile('rb') as stream:
        size = os.fstat(fd).st_size
        client.sendall(struct.pack('>8s8sH', b'NBDMAGIC', b'IHAVEOPT', 3))
        flags, = receive(stream, '>I')
        if flags & ~3 or not flags & 1:
            raise ValueError(f'unsupported NBD client flags: {flags}')
        while True:
            magic, option, n = receive(stream, '>8sII')
            if magic != b'IHAVEOPT' or n > 4096 or len(stream.read(n)) != n:
                raise ValueError('bad option in private disk connection')
            if option == 1:  # NBD_OPT_EXPORT_NAME
                client.sendall(struct.pack('>QH', size, 1 | 4 | 8) + bytes(0 if flags & 2 else 124))
                break
            if option == 7:  # NBD_OPT_GO, default export
                client.sendall(struct.pack('>QIIIHQH', 0x3e889045565a9, option, 3, 12, 0, size, 1 | 4 | 8))
                client.sendall(struct.pack('>QIII', 0x3e889045565a9, option, 1, 0))
                break
            client.sendall(struct.pack('>QIII', 0x3e889045565a9, option, 0x80000001, 0))
        root_writes = []
        flushed = False
        while buf := stream.read(REQUEST.size):
            magic, flags, op, cookie, off, count = REQUEST.unpack(buf)
            if magic != 0x25609513 or off + count > size or count > 32 << 20:
                raise ValueError('invalid private disk request')
            out = b''
            if op == 0 and not flags:  # read
                out = os.pread(fd, count, off)
                if len(out) != count:
                    raise IOError('short backing read')
            elif op == 1 and not flags & ~1:  # write, optional FUA
                data = stream.read(count)
                if len(data) != count:
                    raise IOError('short write request')
                touches_root = False
                if arm.is_set():
                    for pos in range((-off) % BLOCK, len(data) - BLOCK + 1, BLOCK):
                        sector = data[pos:pos + BLOCK]
                        if sector.startswith(ROOT_MAGIC):
                            root_writes.append((off + pos, sector, flushed))
                            touches_root = True
                            flushed = False
                            if len(root_writes) == target:
                                events.put(root_writes)
                                stop.wait(110)
                                return  # Do not write or reply to this request.
                if os.pwrite(fd, data, off) != count:
                    raise IOError('short backing write')
                if flags & 1:
                    os.fdatasync(fd)
                    if touches_root:
                        flushed = True
            elif op == 2 and not flags and not count:  # disconnect
                return
            elif op == 3 and not flags and not count:  # flush
                os.fdatasync(fd)
                if arm.is_set():
                    flushed = True
            else:
                raise ValueError(f'unexpected disk operation {op} flags={flags}')
            client.sendall(struct.pack('>II8s', 0x67446698, 0, cookie) + out)


def dump_member(disk, target):
    # The fixture has one ext4 filesystem and no partition or data offset.
    sp.run(['debugfs', '-R', f'dump /fs.member {target.name}', disk],
           cwd=target.parent, stdout=sp.DEVNULL, stderr=sp.PIPE, check=True)
    return target.read_bytes()


def cut(argv, dst, disk, target, ready):
    arm = threading.Event()
    events = queue.Queue()
    stop = threading.Event()
    endpoint = "disk.sock"
    with socket.socket(socket.AF_UNIX) as listener:
        old = os.open(".", os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.chdir(dst)
            listener.bind(endpoint)
        finally:
            os.fchdir(old)
            os.close(old)
        listener.listen(1)
        listener.settimeout(100)
        argv = [arg if not str(arg).startswith('if=none,id=member,') else
                f'if=none,id=member,format=raw,file=nbd:unix:{endpoint},cache=none' for arg in argv]
        if sum('file=nbd:' in str(arg) for arg in argv) != 1:
            raise ValueError('expected one private QEMU disk')

        def disk_worker():
            fd = os.open(disk, os.O_RDWR | os.O_NOFOLLOW)
            try:
                conn, _ = listener.accept()
                with conn:
                    conn.settimeout(100)
                    serve(conn, fd, arm, target, events, stop)
            except Exception as error:
                events.put(error)
            finally:
                os.close(fd)

        worker = threading.Thread(target=disk_worker, daemon=True)
        worker.start()
        console = dst / 'write-cut.console'
        with sp.Popen(argv, cwd=dst, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.STDOUT) as vm, \
                console.open('xb') as log, selectors.DefaultSelector() as select:
            select.register(vm.stdout, selectors.EVENT_READ)
            deadline = time.monotonic() + 100
            pending = b''
            try:
                while time.monotonic() < deadline:
                    if not events.empty():
                        got = events.get_nowait()
                        if isinstance(got, Exception):
                            raise got
                        vm.kill()
                        if vm.wait(timeout=5) != -signal.SIGKILL:
                            raise RuntimeError('VM did not end with SIGKILL')
                        log.write(b'M3-host: cut before lower descriptor write\n')
                        return before, got
                    if not select.select(0.1):
                        continue
                    chunk = os.read(vm.stdout.fileno(), 65536)
                    if not chunk:
                        break
                    log.write(chunk)
                    *lines, pending = (pending + chunk).split(b'\n')
                    if ready in [line.rstrip(b'\r') for line in lines]:
                        if arm.is_set():
                            raise RuntimeError('overwrite tried to arm twice')
                        before = dump_member(disk, dst / 'before.member')
                        arm.set()
                        vm.stdin.write(b'go\r')
                        vm.stdin.flush()
                raise RuntimeError(f'missing lower cut; see {console}')
            finally:
                if vm.poll() is None:
                    vm.kill()
                    vm.wait(timeout=5)
                stop.set()
                worker.join(timeout=5)


def inspect(dst, disk, before, writes, target):
    after = dump_member(disk, dst / 'after.member')
    end = len(before) - LABEL_AREA
    slots = [base + n * BLOCK for base in (0, end) for n in (1, 2)]
    def generation(sector):
        return int.from_bytes(sector[56:64], 'little')

    roots = [before[at:at + BLOCK] for at in slots]
    if len(before) != len(after) or not all(s.startswith(ROOT_MAGIC) for s in roots) or roots[:2] != roots[2:]:
        raise ValueError('base member does not have two identical descriptor pairs')
    tip = max(roots, key=generation)
    candidate = writes[0][1]
    gen = generation(candidate)
    if gen != generation(tip) + 1 or candidate[72:104] != tip[-32:]:
        raise ValueError('intercepted write does not name the exact successor')
    if len(writes) != target or any(sector != candidate or not barrier for _, sector, barrier in writes):
        raise ValueError('unexpected descriptor or missing preceding lower flush')
    if len(writes) == 2 and writes[0][0] == writes[1][0]:
        raise ValueError('backup and primary did not reach distinct lower blocks')
    selected = tip if target == 1 else candidate
    expected = list(roots)
    if target == 2:
        expected[2 + gen % 2] = candidate
    if [after[at:at + BLOCK] for at in slots] != expected:
        raise ValueError('unexpected raw descriptor state after cut')
    # Both the overwrite and a rename that displaces the last link append
    # five frames. The first is at the predecessor's first free sector.
    frontier = int.from_bytes(candidate[200:208], 'little') - 4 * BLOCK
    if (frontier != int.from_bytes(tip[200:208], 'little') + BLOCK or
            not LABEL_AREA <= frontier < end - 4 * BLOCK):
        raise ValueError('bad new frame range')
    changed = [at for at in range(0, len(before), BLOCK) if before[at:at + BLOCK] != after[at:at + BLOCK]]
    want = list(range(frontier, frontier + 5 * BLOCK, BLOCK))
    if target == 2:
        want.append(end + (1 + gen % 2) * BLOCK)
    if changed != want or any(before[at:at + BLOCK] != bytes(BLOCK) or
                              after[at:at + 8] != b'TIDEFRM\0' for at in want[:5]):
        raise ValueError(f'cut changed unexpected member sectors: {changed}, want {want}')
    print(f'cut before {"backup" if target == 1 else "primary"}: exact five staged frames and raw descriptor pairs; '
          f'expected generation {generation(selected)}', flush=True)
    return selected[-32:].hex()


def inspect_recovery(dst, disk, before, previous, interrupted, writes, initial_target):
    """The second cut must leave exactly the interrupted recovery state."""
    after = dump_member(disk, dst / 'after.member')
    if before != previous or len(after) != len(before):
        raise ValueError('recovery started from different member bytes')
    end = len(before) - LABEL_AREA
    g = int.from_bytes(interrupted[56:64], 'little')
    primary = (1 + g % 2) * BLOCK
    backup = end + primary
    expected = bytearray(before)
    if initial_target == 1:
        if len(writes) != 2 or writes[0][0] == writes[1][0]:
            raise ValueError('reservation did not issue distinct descriptor writes')
        sector = writes[0][1]
        prior_at = (1 + (g - 1) % 2) * BLOCK
        prior = before[prior_at:prior_at + BLOCK]
        allocation = int.from_bytes(interrupted[200:208], 'little') + BLOCK
        if (not LABEL_AREA <= allocation < end or before[allocation:allocation + BLOCK] != bytes(BLOCK) or
                after[allocation:allocation + 8] != b'TIDEFRM\0' or
                int.from_bytes(sector[56:64], 'little') != g or sector[72:104] != prior[-32:] or
                sector[136:200] != prior[136:200] or sector[264:328] != prior[264:328] or
                int.from_bytes(sector[200:208], 'little') != allocation):
            raise ValueError('recovery reservation changed more than the allocator')
        expected[allocation:allocation + BLOCK] = after[allocation:allocation + BLOCK]
        expected[backup:backup + BLOCK] = sector
    else:
        if len(writes) != 1 or before[backup:backup + BLOCK] != interrupted:
            raise ValueError('repair did not start with the exact backed-up descriptor')
        sector = interrupted
    if any(image != sector or not barrier for _, image, barrier in writes) or after != expected:
        raise ValueError('unexpected descriptor, missing flush, or changed retained or abandoned bytes')
    kind = 'allocator reservation' if initial_target == 1 else 'exact primary repair'
    print(f'cut during {kind}: selected generation {g}, primary did not reach media', flush=True)
    return sector


def check_handback(before, after, cut_descriptor, target, *, native=False):
    """The native write may append, never overwrite a staged or retained frame."""
    end = len(before) - LABEL_AREA
    old_then_staged = int.from_bytes(cut_descriptor[200:208], 'little') + BLOCK
    if len(before) != len(after) or not LABEL_AREA < old_then_staged < end:
        raise ValueError('bad taken-over member geometry')
    if before[LABEL_AREA:old_then_staged] != after[LABEL_AREA:old_then_staged]:
        raise ValueError('handback changed a retained or staged frame')
    copies = [[after[base + n * BLOCK:base + (n + 1) * BLOCK] for n in (1, 2)] for base in (0, end)]
    if copies[0] != copies[1] or not all(root.startswith(ROOT_MAGIC) for root in copies[0]):
        raise ValueError('handback did not leave two exact root pairs')
    cut_generation = int.from_bytes(cut_descriptor[56:64], 'little')
    generation = cut_generation + (1 if native or target == 1 else 2)
    root = copies[0][generation % 2]
    if int.from_bytes(root[56:64], 'little') != generation:
        raise ValueError('handback did not leave the expected generation')
    prior = copies[0][(generation - 1) % 2]
    if int.from_bytes(prior[56:64], 'little') != generation - 1 or root[72:104] != prior[-32:]:
        raise ValueError('recovery did not leave an exact predecessor and successor')
    if native and target == 2 and prior != cut_descriptor:
        raise ValueError('native recovery did not mirror the exact backed-up descriptor')
    if native and target == 1:
        base_generation = cut_generation - 1
        at = (1 + base_generation % 2) * BLOCK
        selected = before[at:at + BLOCK]
        if (prior[72:104] != selected[-32:] or prior[136:200] != selected[136:200] or
                prior[264:328] != selected[264:328] or
                int.from_bytes(prior[200:208], 'little') != old_then_staged):
            raise ValueError('native suffix reservation changed more than the allocator')
    appended = 6 if target == 1 else 5
    frontier = int.from_bytes(root[200:208], 'little') + BLOCK
    if frontier != old_then_staged + appended * BLOCK:
        raise ValueError('handback did not append the expected number of frames')
    if before[old_then_staged:frontier] != bytes(appended * BLOCK) or any(
            after[at:at + 8] != b'TIDEFRM\0' for at in range(old_then_staged, frontier, BLOCK)):
        raise ValueError('handback did not use only fresh member slots')
    if before[frontier:end] != after[frontier:end]:
        raise ValueError('handback changed the remaining append suffix')
    print(f'handback generation {generation} retained old and staged frame bytes, appended {appended} frames', flush=True)
    return root[-32:].hex()
