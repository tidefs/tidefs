# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""The worker stays inside the real member barrier until the client releases it."""
import concurrent.futures as futures
import array
import errno
import hashlib
import json
import mmap
import multiprocessing
import os
from pathlib import Path
import signal
import socket
import struct
import subprocess
import sys
import time

stage, phase, mount, owner, pool, ctl, provider, work = sys.argv[1:]
root = Path(mount)
assert phase == 'observe-cleanup' or root.is_mount()
orphan_tail = stage in {'hold-rename-marker-error', 'hold-rename-receipt-cut'}
rename = orphan_tail or stage in {'hold-rename', 'hold-rename-cut'}
create = stage in {'hold-create', 'hold-create-cut', 'hold-create-error'}
stamp = stage in {'hold-stamp', 'hold-stamp-cut', 'hold-stamp-error'}
failed = stage in {'hold-error', 'hold-create-error', 'hold-stamp-error'}
new_time = (1_550_000_000_123_456_789, 1_600_000_000_987_654_321)
batch = stage.startswith('hold-batch-')
order = stage.startswith('hold-order-')
assert order or batch or rename or create or stamp or stage in {'hold-close', 'hold-error', 'hold-sync', 'hold-preseal', 'hold-mixed', 'sync-cut'}
selecting = rename or create or stamp or stage in {'hold-sync', 'sync-cut', 'hold-preseal'}
cut = orphan_tail or stage in {'sync-cut', 'hold-rename-cut', 'hold-create-cut', 'hold-stamp-cut'}
mixed = orphan_tail or stage == 'hold-mixed'
arrived = Path(work) / 'arrived'
release = Path(work) / 'release'
marker = b's8-raw-member-fail-this-one-append-only'
page = 4096


def data(label, prefix=b''):
    return prefix + hashlib.shake_256(label.encode()).digest(4096 - len(prefix))


seed = {name: data(name) for name in ('older', 'younger', 'cold')}
if stage == 'hold-batch-bitmap':
    # Root plus 62 files occupy 1..63 before remount. Keep real maps in
    # the prefix and unrelated names after them in inode-number order.
    seed.update({f'seed-{i:02}': b'' for i in range(59)})
updates = {'older': data('first', marker), 'younger': data('second')}
if rename:
    seed['victim'] = data('surviving open victim')
    if orphan_tail:
        seed['tail-read'] = data('never observed before the orphan write')
source = root / ('left/older' if rename else 'older')
destination = root / 'right' / 'victim'


def pathname(name):
    if name == 'older':
        return source
    if name == 'victim':
        return destination
    return root / name

offset = 0
patch = updates['younger']
if mixed:
    # Keep a clean prefix and suffix of this fully allocated, selected base.
    seed['younger'] = hashlib.shake_256(b'younger verified base').digest(64 * 1024)
    offset = page
    patch = hashlib.shake_256(b'younger dirty pages').digest(2 * page)
    updates['younger'] = seed['younger'][:offset] + patch + seed['younger'][offset + len(patch):]


# Start the sampler before opening any mounted file. Even CLOEXEC file
# descriptors cause Linux FLUSH during a status subprocess's exec. That
# would itself close a duplicate writer while measuring the held barrier.
if phase == 'write':
    sampler = futures.ProcessPoolExecutor(1, mp_context=multiprocessing.get_context('fork'))
    sampler.submit(os.getpid).result(timeout=3)


def status():
    command = [ctl, 'pool', 'status', pool, '--json']
    report = json.loads(sampler.submit(subprocess.check_output, command, timeout=3).result(timeout=4))
    assert report['pid'] == int(owner) and report['mountpoint'] == mount
    service = report['host_io']
    assert service['provider_pid'] == int(provider) and not service['lost'], service
    return service


# Read-only observers of the disposable singleton fixture's v3 raw wire.
# These functions never choose a recovery path or write to the member.
member = Path(work) / 'member.img'
selector_slots = (282624, 286720, 290816)
root_key_name = b'tidefs:canonical-pool-root:v1'

def number(buf, at, size=8):
    return int.from_bytes(buf[at:at + size], 'little')


def b3(data, context=None):
    args = ['b3sum'] if context is None else ['b3sum', '--derive-key', context]
    if phase == 'write':
        digest = sampler.submit(subprocess.check_output, args, input=data, timeout=3).result(timeout=4)
    else:
        digest = subprocess.check_output(args, input=data, timeout=3)
    return bytes.fromhex(digest.split()[0].decode())


def name_key(name):
    mask = (1 << 64) - 1
    words = []
    for lane in range(1, 5):
        n = 0xcbf29ce484222325 ^ 0x5649424546534b31 ^ ((lane * 0x9e3779b97f4a7c15) & mask)
        for byte in len(name).to_bytes(8, 'little') + name:
            n = ((n ^ byte) * 0x100000001b3) & mask
            n ^= ((n << 23) & mask) | (n >> 41)
        words.append(n)
    return struct.pack('<4Q', *words)


def receipt_key(key):
    return b'TFSPRCPT' + b3(b'receipt' + key, 'TideFS pool placement receipt object key v1')[8:]


def tio5():
    # Count=1 grants one endpoint per lane. This sends no member request
    # and closes every received right; a legacy listener cannot satisfy it.
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as conn:
        conn.settimeout(3)
        conn.connect('/run/tidefs/host-io/register')
        conn.sendall(b'TIO5' + bytes([0xf1, 40, 48, 8, 16, 178, 6, 1, 10, 6, 2, 66]))
        for lane in range(7):
            data, rights, flags, _ = conn.recvmsg(1, socket.CMSG_SPACE(16))
            assert data == bytes([lane]) and not flags & socket.MSG_CTRUNC, (lane, data, flags)
            received = []
            for level, kind, value in rights:
                assert level == socket.SOL_SOCKET and kind == socket.SCM_RIGHTS
                received.extend(array.array('i', value))
            for fd in received:
                os.close(fd)
            assert len(received) == (3 if lane == 6 else 1)


def choices(fd):
    return [os.pread(fd, 216, at) for at in selector_slots]


def frame(raw, start):
    h = raw[start:start + 96]
    assert len(h) == 96 and h[:15] == b'VLOSREC1\x03\x00\x01\x00\x60\x00\x00', (start, h[:16])
    end = start + 224 + number(h, 24)
    footer = end - 128
    assert end <= len(raw) and raw[footer:footer + 8] == b'VLOSEND2' and raw[footer + 16:footer + 24] == b'VLOSINT4'
    payload = raw[start + 96:footer]
    assert h[32:40] == b3(payload, 'TideFS payload checksum')[:8]
    return h, payload, end


def fields(log, kind):
    prefix = f'S8_RENAME {kind} '
    rows = [line[len(prefix):] for line in (Path(work) / log).read_text().splitlines() if line.startswith(prefix)]
    assert len(rows) == 1, (log, kind, rows)
    return {key: int(value) for key, value in (pair.split('=') for pair in rows[0].split())}


def selected_root(raw, choice, root_at, receipt_at):
    h, root_bytes, end = frame(raw, root_at)
    r, receipt, _ = frame(raw, receipt_at)
    assert h[56:88] == name_key(root_key_name) and end == receipt_at
    assert r[56:88] == receipt_key(h[56:88]) and r[15] in (1, 2)
    assert number(h, 16) + 1 == number(r, 16) == number(choice, 8)
    assert b3(r[16:24] + r[48:56] + bytes([r[15] == 2]) + receipt,
              'tidefs:raw-member:selected-receipt') == choice[16:48]
    assert receipt[:8] in (b'TFSPRC2\0', b'TFSPRC3\0') and receipt[8:40] == h[56:88]
    assert number(receipt, 60) == len(root_bytes) and receipt[72:104] == b3(root_bytes)
    assert root_bytes[:8] == b'TFSPOOL1' and b3(root_bytes[:-32]) == root_bytes[-32:]
    return root_bytes


def tail_witness(before, victim_id):
    proof = fields('service.log', 'selected')
    fault = fields('service.log', 'provider-receipt' if stage.endswith('receipt-cut') else 'provider-marker')
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as raw:
        a, b, w = choices(f.fileno())
        assert len(a) == 216 and a == b == w and a != before and number(a, 8) == proof['birth']
        assert number(a, 0) == number(before, 0) + 1 and not any(a[48:184])
        receipt, _, end = frame(raw, proof['receipt'])
        assert receipt[15] == 2 and number(receipt, 48) == number(before, 8) and end == proof['end']
        selected_root(raw, a, proof['root'], proof['receipt'])
        marker_key = name_key(b'tidefs.local-filesystem.v1.orphan-index')
        if stage.endswith('receipt-cut'):
            # The derivative marker exists as a real record but its paired
            # receipt has not written a single byte. It is not authority.
            assert fields('service.log', 'provider-marker-synced')['offset'] == end
            h, body, end = frame(raw, end)
            assert h[56:88] == marker_key and len(body) == 52 and number(body, 0, 4) == 1
            assert number(body, 12) == victim_id and number(h, 16) == proof['birth'] + 1
        assert end == fault['offset'] and raw[end:end + 96] == bytes(96)
        assert fault['birth'] == proof['birth'] + (2 if stage.endswith('receipt-cut') else 1)
    return a, proof


def cold_cleanup_witness(state):
    # Follow the selected Pool root to the reclaim index and content-addressed
    # page. Bytes from an unselected or retired page do not count.
    note = (Path(work) / 'cleanup.log').read_text()
    assert note.count('orphan-cleanup: found 1 orphaned inode(s); reclaiming') == 1, note
    assert note.count('orphan-cleanup: reconciled 1 orphans (1 state inodes, 0 dir entries, ') == 1, note
    with member.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as raw:
        a, b, w = choices(f.fileno())
        prior = bytes.fromhex(state['choice'])
        assert a == b == w and number(a, 0) == number(prior, 0) + 1 and number(a, 8) > number(prior, 8)
        wanted = {name_key(root_key_name), receipt_key(name_key(root_key_name))}
        at = 0
        root_at = r_at = None
        records = {}
        while (at := raw.find(b'VLOSREC1', at)) >= 0:
            h = raw[at:at + 96]
            birth = number(h, 16)
            if len(h) == 96 and h[:15] == b'VLOSREC1\x03\x00\x01\x00\x60\x00\x00' and 0 < birth <= number(a, 8):
                key = h[56:88]
                records.setdefault(key, []).append(at)
                if key in wanted and birth == number(a, 8) - (key == name_key(root_key_name)):
                    if key == name_key(root_key_name):
                        assert root_at is None
                        root_at = at
                    else:
                        assert r_at is None
                        r_at = at
            at += 8
        assert root_at is not None and r_at is not None
        body = selected_root(raw, a, root_at, r_at)
        assert number(body, 8, 2) == 3 and body[38] == 0
        catalog, props, roots, cursors, frontiers = struct.unpack_from('<5I', body, 18)
        indexes = number(body, 39, 4)
        start = 43 + catalog + props + 97 * roots + 80 * cursors + 24 * frontiers
        assert len(body) == start + indexes * 48 + 32
        digests = [body[at + 16:at + 48] for at in range(start, start + indexes * 48, 48)
                   if body[at:at + 16] == bytes(16)]
        assert len(digests) == 1

        def dependency(key, digest):
            for pos in reversed(records.get(key, ())):
                _, payload, _ = frame(raw, pos)
                if b3(payload) == digest:
                    return payload
            raise AssertionError(f'missing selected dependency {key.hex()}')

        index = dependency(b3(b'tidefs:fs-reclaim-index:v1\0' + bytes(16) + digests[0]), digests[0])
        assert index[:8] == b'VLFSRQI1' and (len(index) - 8) % 34 == 0
        tombstones = set()
        for at in range(8, len(index), 34):
            digest = index[at + 2:at + 34]
            page_bytes = dependency(b3(b'tidefs:fs-reclaim-page:v1\0' + digest), digest)
            count = number(index, at, 2)
            assert 0 < count <= 1024 and len(page_bytes) == 42 * count
            for i in range(0, len(page_bytes), 42):
                if number(page_bytes, i + 40, 2) == 3:
                    assert page_bytes[i + 32:i + 40] == b'\xff' * 8
                    tombstones.add(page_bytes[i:i + 32])
        wanted = name_key(f"tidefs.local-filesystem.v1.inode/{state['victim']:016x}".encode())
        assert tombstones == {wanted}, (tombstones, wanted.hex())
        print(json.dumps(dict(stage=stage, cleanup_receipt=number(a, 8), victim=state['victim'], tombstone=wanted.hex())), flush=True)
    return a


def sync_directory():
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def check_recovery():
    expected = seed.copy()
    if not failed:
        expected['older'] = updates['older']
    if create and not failed:
        expected['fresh'] = b''
        fresh = (root / 'fresh').stat()
        assert fresh.st_ino == int((Path(work) / 'created').read_text())
        assert fresh.st_mode & 0o777 == 0o600 and fresh.st_nlink == 1
    if stamp:
        attr = source.stat()
        expected_times = json.loads((Path(work) / 'prior-times').read_text()) if failed else list(new_time)
        assert [attr.st_atime_ns, attr.st_mtime_ns] == expected_times, (attr, expected_times)
    if not failed and not cut:
        expected['younger'] = updates['younger']
    if rename:
        expected['victim'] = expected.pop('older')
        children = {root / 'left', root / 'right', root / 'cold', root / 'younger'}
        if orphan_tail:
            children.add(root / 'tail-read')
        assert set(root.iterdir()) == children
        assert list((root / 'left').iterdir()) == []
        assert list((root / 'right').iterdir()) == [destination]
    else:
        assert {file.name for file in root.iterdir()} == set(expected)
    for _ in range(2):
        for name, image in expected.items():
            assert pathname(name).read_bytes() == image, name
    print('cold recovery:', stage, sorted(expected), flush=True)


def direct_read(fd, length, offset):
    # Bypass kernel pages but not hosted READ. Supply a page-aligned buffer.
    with mmap.mmap(-1, length) as aligned:
        got = os.preadv(fd, [aligned], offset)
        assert got == length, (got, length, offset)
        return aligned[:got]


def hold():
    owner_fd = os.pidfd_open(int(owner))
    older = os.open(source, os.O_RDWR)
    if rename:
        victim = os.open(destination, os.O_RDONLY)
        old_identity, new_identity = os.fstat(victim).st_ino, os.fstat(older).st_ino
        assert old_identity != new_identity
        if orphan_tail:
            assert os.fstat(victim).st_nlink == 1 and os.pread(victim, page, 0) == seed['victim']
    younger = os.open(root / 'younger', os.O_RDWR)
    read_flags = os.O_RDONLY | (os.O_DIRECT if mixed else 0)
    observer = os.open(root / 'younger', read_flags)
    cold = os.open(root / 'cold', read_flags)
    before = status()
    if orphan_tail:
        tail_read = os.open(root / 'tail-read', read_flags)
        tio5()
    if stamp:
        prior = os.fstat(older)
        (Path(work) / 'prior-times').write_text(json.dumps([prior.st_atime_ns, prior.st_mtime_ns]))
    assert os.pwrite(older, updates['older'], 0) == 4096
    if orphan_tail:
        key = name_key(b'tidefs.local-filesystem.v1.orphan-index')
        spec = Path(work) / 'rename.keys.new'
        spec.write_bytes(key + receipt_key(key))
        spec.rename(Path(work) / 'rename.keys')
    successor_sync = None
    with futures.ThreadPoolExecutor(max_workers=3) as clients:
        if create:
            blocked = clients.submit(os.open, root / 'fresh', os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
        elif stamp:
            blocked = clients.submit(os.utime, older, ns=new_time)
        elif rename:
            blocked = clients.submit(os.replace, source, destination)
        else:
            blocked = clients.submit(os.fsync if selecting else os.close, older)
        try:
            deadline = time.monotonic() + 6
            while not arrived.exists():
                assert not blocked.done() and time.monotonic() < deadline, 'provider did not hold older operation'
                time.sleep(.005)
            during = status()
            assert during['selecting'] == selecting, during
            assert during['lanes']['barrier']['held'] == 1, during
            if orphan_tail or create or stamp:
                with member.open('rb') as raw:
                    a, b, w = choices(raw.fileno())
                assert len(a) == 216 and a == b and a != w and number(w, 0) == number(a, 0) + 1
                predecessor = a
            started = time.monotonic_ns()
            written = clients.submit(os.pwrite, younger, patch, offset)
            if mixed:
                assert written.result(timeout=3) == len(patch)
                sample = status()
                assert sample['lanes']['write_input']['terminal'] > during['lanes']['write_input']['terminal']
                # Attribute each delta to one mounted request. The mixed
                # reply includes the selected prefix and one dirty page;
                # the dirty-only window reads the other dirty page.
                cases = (
                    ('cold', cold, 0, seed['cold'], 'member_terminal'),
                    ('dirty-only', observer, 2 * page, patch[page:], 'window_terminal'),
                    ('mixed', observer, 0, updates['younger'][:2 * page], 'member_terminal'),
                )
                for label, fd, start, expected, lane in cases:
                    assert clients.submit(direct_read, fd, len(expected), start).result(timeout=3) == expected, label
                    observed = status()
                    prior = sample['lanes']['read']
                    after_read = observed['lanes']['read']
                    assert after_read[lane] > prior[lane], (label, lane, prior, after_read)
                    other = 'member_terminal' if lane == 'window_terminal' else 'window_terminal'
                    assert after_read[other] == prior[other], (label, other, prior, after_read)
                    assert observed['lanes']['barrier']['held'] == 1 and not blocked.done() and not release.exists()
                    print(json.dumps(dict(stage=stage, read=label, offset=start, bytes=len(expected),
                                          lane=lane, before=prior, held=after_read)), flush=True)
                    sample = observed
            else:
                independent = clients.submit(os.pread, cold, 4096, 0)
                assert written.result(timeout=3) == 4096
                assert independent.result(timeout=3) == seed['cold']
                assert clients.submit(os.pread, observer, 4096, 0).result(timeout=3) == updates['younger']
            elapsed = time.monotonic_ns() - started
            after = status()
            for lane in ('read', 'write_input'):
                assert after['lanes'][lane]['terminal'] > during['lanes'][lane]['terminal'], (lane, after)
            assert during['lanes']['write_input']['terminal'] > before['lanes']['write_input']['terminal']
            assert after['lanes']['barrier']['held'] == 1 and not blocked.done() and not release.exists()
            print(json.dumps(dict(stage=stage, elapsed_ns=elapsed, before=before, held=after)), flush=True)
            if stage == 'hold-preseal':
                # No prior close of B. fsync must start the paid install,
                # release its WRITE execution port, yet leave both normal
                # choices and the first prepared successor unchanged.
                with member.open('rb') as raw:
                    held = choices(raw.fileno())
                    left, right, prepared = held
                    assert left == right and number(prepared, 0) == number(left, 0) + 1
                    successor_sync = clients.submit(os.fsync, younger)
                    deadline = time.monotonic() + 4
                    while True:
                        now = status()
                        assert not blocked.done() and not successor_sync.done() and not release.exists()
                        assert now['selecting'] and now['lanes']['barrier'] == after['lanes']['barrier']
                        assert choices(raw.fileno()) == held
                        lane = now['lanes']['write']
                        if lane['install_terminal'] > after['lanes']['write']['install_terminal']:
                            assert lane['held'] == 0 and now['installing']
                            break
                        assert time.monotonic() < deadline, 'direct FSYNC did not transfer independent bytes'
                        time.sleep(.005)
                    print(json.dumps(dict(stage=stage, sealed=now)), flush=True)
        finally:
            release.touch(exist_ok=False)
        if orphan_tail:
            tail_gate = Path(work) / 'rename-tail-arrived'
            tail_release = Path(work) / 'rename-tail-release'
            deadline = time.monotonic() + 6
            while not tail_gate.exists():
                assert not blocked.done() and time.monotonic() < deadline, 'provider did not reach the exact orphan write'
                time.sleep(.005)
            assert not blocked.done() and not tail_release.exists()
            # A new direct read must reach the member while the original
            # rename still owns its ticket and protected completion port.
            held = status()
            assert held['lanes']['barrier']['held'] == 1
            assert clients.submit(direct_read, tail_read, page, 0).result(timeout=3) == seed['tail-read']
            done = status()
            assert done['lanes']['read']['member_terminal'] > held['lanes']['read']['member_terminal']
            assert done['lanes']['barrier']['held'] == 1 and not blocked.done() and not tail_release.exists()
            choice, proof = tail_witness(predecessor, old_identity)
            assert choice == w, 'a different root got selected after the provider gate'
            evidence = dict(victim=old_identity, source=new_identity, choice=choice.hex(), **proof)
            (Path(work) / 'rename-cut.json').write_text(json.dumps(evidence))
            if stage.endswith('receipt-cut'):
                signal.pidfd_send_signal(owner_fd, signal.SIGKILL)
                rejected(blocked, {errno.ECONNABORTED, errno.ENOTCONN})
                assert not tail_release.exists()
                tail_release.touch(exist_ok=False)
            else:
                tail_release.touch(exist_ok=False)
                rejected(blocked, {errno.EIO})
                assert (Path(work) / 'service.log').read_text().splitlines().count('S8_RENAME provider-marker-eio') == 1
                rejected(clients.submit(os.fsync, younger), {errno.EIO})
                signal.pidfd_send_signal(owner_fd, signal.SIGKILL)
            os.close(owner_fd)
            return
        if failed:
            try:
                blocked.result(timeout=5)
            except OSError as error:
                assert error.errno == errno.EIO, error
            else:
                raise AssertionError(f'{stage} accepted injected barrier failure')
            try:
                os.fsync(younger)
            except OSError as error:
                assert error.errno == errno.EIO, error
            else:
                raise AssertionError('younger sync escaped failed selector')
        else:
            result = blocked.result(timeout=5)
            if create or stamp:
                with member.open('rb') as raw:
                    assert choices(raw.fileno()) == [w] * 3
                if create:
                    assert os.fstat(result).st_size == 0
                    (Path(work) / 'created').write_text(str(os.fstat(result).st_ino))
                    if not cut:
                        os.close(result)
                else:
                    attr = os.fstat(older)
                    assert (attr.st_atime_ns, attr.st_mtime_ns) == new_time, attr
            if rename:
                assert not source.exists()
                assert destination.stat().st_ino == new_identity
                assert os.fstat(victim).st_ino == old_identity
                assert os.fstat(victim).st_nlink == 0
                assert os.pread(victim, page, 0) == seed['victim']
                assert os.pread(older, page, 0) == updates['older']
                if not cut:
                    os.close(victim)
                    os.close(older)
                    assert destination.read_bytes() == updates['older']
            if not cut:
                if not selecting:
                    committed = os.open(root / 'older', os.O_RDONLY)
                    os.fsync(committed)
                    os.close(committed)
                if successor_sync is not None:
                    successor_sync.result(timeout=5)
                    assert status()['lanes']['write']['terminal'] == lane['terminal'], 'reissued successor'
                else:
                    os.fsync(younger)
                sync_directory()
        # Do not let process teardown, release or export sync the younger
        # write. In the cut cases only FSYNC or the rename itself can
        # have selected a root. Keep the unlinked target open across loss.
        signal.pidfd_send_signal(owner_fd, signal.SIGKILL)
    os.close(owner_fd)


def rejected(call, errors):
    try:
        call.result(timeout=5)
    except OSError as error:
        assert error.errno in errors, error
    else:
        raise AssertionError('rename or fenced operation succeeded unexpectedly')


def order_test():
    # Use the same marked file as the other holds, but admit it LAST.
    # Inode order, write order and the physical installation ticket are
    # deliberately different. Nobody may close a handle before owner loss.
    files = ('older', 'cold', 'younger')
    updates['cold'] = data('middle edit')
    together = stage in {'hold-order-group', 'hold-order-data', 'hold-order-group-error', 'hold-order-seal-error'}
    body_failure = stage == 'hold-order-seal-error'
    prior = {name: data('published ' + name) for name in files} if together else seed
    count = {'hold-order-first': 1, 'hold-order-second': 2, 'hold-order-all': 3,
             'hold-order-group': 3, 'hold-order-data': 3, 'hold-order-error': 0,
             'hold-order-group-error': 0, 'hold-order-seal-error': 0}[stage]
    if phase == 'verify':
        assert {p.name for p in root.iterdir()} == set(files)
        for name in files:
            expected = updates[name] if name in files[:count] else prior[name]
            assert (root / name).read_bytes() == expected, (stage, name)
        print('cold recovery:', stage, 'installed:', files[:count], 'old:', files[count:], flush=True)
        return
    assert phase == 'write'
    owner_fd = os.pidfd_open(int(owner))
    handles = {name: os.open(root / name, os.O_RDWR) for name in files}
    if together:
        # Ordinary reads cannot mint publication evidence. Give this owner
        # a selected predecessor for every name, without the fault marker.
        for name in files:
            assert os.pwrite(handles[name], prior[name], 0) == page
            os.fsync(handles[name])
        assert not arrived.exists()
        before = status()['lanes']['barrier']['terminal']
    with member.open('rb') as raw:
        initial = choices(raw.fileno())
        assert len(initial[0]) == 216 and initial == [initial[0]] * 3
        for name in reversed(files):
            assert os.pwrite(handles[name], updates[name], 0) == page
        assert choices(raw.fileno()) == initial
        with futures.ThreadPoolExecutor(1) as clients:
            sync = os.fdatasync if stage == 'hold-order-data' else os.fsync
            first = clients.submit(sync, handles[files[0]])
            try:
                limit = time.monotonic() + 6
                while not arrived.exists():
                    if first.done():
                        raise AssertionError(f'no held selection: {first.result()}')
                    assert time.monotonic() < limit
                    time.sleep(.005)
                live = status()
                assert live['selecting'] == (not body_failure) and live['lanes']['barrier']['held'] == 1, live
                primary, mate, witness = choices(raw.fileno())
                assert primary == mate == initial[0]
                if body_failure:
                    assert witness == primary and live['installing'], live
                else:
                    assert number(witness, 0) == number(primary, 0) + 1
                if together:
                    assert live['lanes']['barrier']['terminal'] == before + int(not body_failure), live
                    with mmap.mmap(raw.fileno(), 0, access=mmap.ACCESS_READ) as media:
                        for name in files:
                            assert media.find(updates[name]) >= 0, (stage, name, 'missing grouped payload')
                assert not first.done()
            finally:
                release.touch()
            if count == 0:
                rejected(first, {errno.EIO})
                rejected(clients.submit(os.fsync, handles[files[-1]]), {errno.EIO})
            else:
                first.result(timeout=6)
                assert choices(raw.fileno()) == [witness] * 3
                for name in files[1:count]:
                    os.fsync(handles[name])
                    selected = choices(raw.fileno())
                    if together:
                        assert selected == [witness] * 3, (stage, name, 'second selection')
                    else:
                        assert selected == [selected[0]] * 3 and number(selected[0], 0) == number(witness, 0) + 1
                        witness = selected[0]
                # Read only after the final requested selection: atime is a
                # separate edit and would invalidate the independence proof.
                for name, fd in handles.items():
                    assert os.pread(fd, page, 0) == updates[name], name
            signal.pidfd_send_signal(owner_fd, signal.SIGKILL)
        # Distinguish an unselected physical install from a deferred buffer.
        # Even a failed metadata prepare follows a successful first seal.
        with mmap.mmap(raw.fileno(), 0, access=mmap.ACCESS_READ) as media:
            for i, name in enumerate(files):
                assert (media.find(updates[name]) >= 0) == (together or i < max(1, count)), (name, stage)
    os.close(owner_fd)


def batch_test():
    # Keep the marked content barrier, then hold the next member sync.
    # No unrelated fd can cause FLUSH in the sampler (forked above).
    records = Path(work) / 'batch.json'
    surviving = stage not in {'hold-batch-cut', 'hold-batch-error'}
    if phase == 'verify':
        expected = json.loads(records.read_text()) if surviving else {}
        assert {p.name for p in root.iterdir()} == set(seed) | set(expected)
        for name, image in seed.items():
            assert (root / name).read_bytes() == image
        for name, inode in expected.items():
            path = root / name
            st = path.stat()
            assert (st.st_ino, st.st_mode & 0o777, st.st_nlink) == (inode, 0o600, 1)
            if name in ('new', 'first'):
                assert (st.st_atime_ns, st.st_mtime_ns) == new_time, (st, new_time)
                assert path.read_bytes() == updates['older' if name == 'new' else 'younger']
            else:
                assert path.read_bytes() == b''
        print('cold recovery:', stage, sorted(expected), flush=True)
        return
    assert phase == 'write'
    owner_fd = os.pidfd_open(int(owner))
    raw_fd = os.open(member, os.O_RDONLY)
    before = choices(raw_fd)
    assert len(before[0]) == 216 and before == [before[0]] * 3
    identities = {}

    def create_one(name, extra=0):
        handle = os.open(root / name, os.O_CREAT | os.O_EXCL | os.O_RDWR | extra, 0o600)
        identities[name] = os.fstat(handle).st_ino
        return handle

    def pressure():
        # Do not let explicit sync or final close pay for this boundary.
        handles = []
        for i in range(64):
            handles.append(create_one(f'empty-{i}'))
            if arrival.is_set():
                return handles
        raise AssertionError('64 additional creates without a selection')

    with futures.ThreadPoolExecutor(max_workers=1) as clients:
        def unselected(call, *args):
            future = clients.submit(call, *args)
            limit = time.monotonic() + 6
            while not future.done():
                if arrived.exists() or time.monotonic() >= limit:
                    release.touch()
                    raise AssertionError(f'premature publication or hung edit: {call}')
                time.sleep(.005)
            result = future.result()
            assert not arrived.exists() and choices(raw_fd) == before, call
            return result

        # A second create and two explicit timestamps are not a request
        # to install an intermediate body. Keep both descriptors open.
        repeat = stage == 'hold-batch-file'
        if repeat:
            first = unselected(create_one, 'first')
            intermediate = data('never-seal')
            assert unselected(os.pwrite, first, intermediate, 0) == len(intermediate)
            unselected(lambda: os.utime(first, ns=new_time))
        handle = unselected(create_one, 'new')
        try:
            unselected(create_one, 'new')
        except FileExistsError:
            pass
        else:
            raise AssertionError('accepted duplicate create')
        assert unselected(os.pwrite, handle, updates['older'], 0) == len(updates['older'])
        assert os.pread(handle, 4096, 0) == updates['older']
        unselected(lambda: os.utime(handle, ns=new_time))
        assert os.fstat(handle).st_mtime_ns == new_time[1]
        if repeat:
            assert os.fstat(first).st_mtime_ns == new_time[1]
            assert os.pread(first, len(intermediate), 0) == intermediate
            live = status()
            assert not live['selecting'] and not live['installing'], live
            lanes = live['lanes']
            assert lanes['write_input']['terminal'] == 2, live
            assert lanes['barrier']['terminal'] == lanes['write']['install_terminal'] == 0, live
            assert unselected(os.pwrite, first, updates['younger'], 0) == len(updates['younger'])
            assert os.pread(first, 4096, 0) == updates['younger']
            unselected(lambda: os.utime(first, ns=new_time))
            unselected(os.close, first)
            first_done = status()['lanes']
            assert first_done['write_input']['terminal'] == 3, first_done
            assert first_done['barrier']['terminal'] == 1, first_done
            assert first_done['write']['install_terminal'] == 0, first_done
        unselected(os.close, handle)
        empty = unselected(create_one, 'empty')
        if stage == 'hold-batch-bitmap':
            assert (identities['new'], identities['empty']) == (64, 65), identities
            peer = unselected(create_one, 'peer')
            assert identities['peer'] == 66 and os.fstat(peer).st_size == 0
        assert len(set(identities.values())) == len(identities)
        after = status()['lanes']
        # The fresh singleton body takes the combined prefix route,
        # not a disjoint Install followed by a separate barrier.
        bodies = 2 if repeat else 1
        assert after['write_input']['terminal'] == bodies + int(repeat), after
        assert after['barrier']['terminal'] == bodies and not after['barrier']['held'], after
        assert after['write']['install_terminal'] == 0, after
        with mmap.mmap(raw_fd, 0, access=mmap.ACCESS_READ) as media:
            assert media.find(updates['older']) >= 0, 'missing sealed body'
            if repeat:
                assert media.find(updates['younger']) >= 0, 'missing first sealed body'
                assert media.find(intermediate) < 0, 'sealed a superseded body'
        if stage != 'hold-batch-cut':
            if stage == 'hold-batch-sync':
                future = clients.submit(create_one, 'sync', os.O_SYNC)
            elif stage == 'hold-batch-pressure':
                import threading
                arrival = threading.Event()
                future = clients.submit(pressure)
            elif stage == 'hold-batch-directory':
                future = clients.submit(sync_directory)
            else:
                future = clients.submit(os.fsync, empty)
            try:
                limit = time.monotonic() + 8
                while not arrived.exists():
                    if future.done():
                        raise AssertionError(f'no held selection: {future.result()}')
                    assert time.monotonic() < limit
                    time.sleep(.005)
                during = status()
                assert during['selecting'] and during['lanes']['barrier']['held'] == 1, during
                primary, mate, witness = choices(raw_fd)
                assert primary == mate == before[0] and number(witness, 0) == number(primary, 0) + 1
                assert not future.done()
                if stage == 'hold-batch-pressure':
                    arrival.set()
            finally:
                release.touch()
            if surviving:
                future.result(timeout=6)
                assert choices(raw_fd) == [witness] * 3
                records.write_text(json.dumps(identities))
            else:
                rejected(future, {errno.EIO})
                rejected(clients.submit(os.fsync, empty), {errno.EIO})
        # No export, next handle release, sync or process exit before loss.
        signal.pidfd_send_signal(owner_fd, signal.SIGKILL)
    os.close(owner_fd)
    os.close(raw_fd)


if phase == 'seed':
    if rename:
        source.parent.mkdir()
        destination.parent.mkdir()
    for name, image in seed.items():
        with pathname(name).open('xb', buffering=0) as fd:
            if image:
                n = os.write(fd.fileno(), image)
                assert n == len(image), (name, n, len(image))
                os.fsync(fd.fileno())
    sync_directory()
elif order:
    order_test()
elif batch:
    batch_test()
elif phase == 'write':
    hold()
elif orphan_tail:
    assert phase in {'verify', 'observe-cleanup', 'cleanup', 'final'}
    evidence = json.loads((Path(work) / 'rename-cut.json').read_text())
    if phase == 'observe-cleanup':
        assert (Path(work) / 'cleanup-synced').is_file()
        choice = cold_cleanup_witness(evidence)
        (Path(work) / 'rename-cleanup.choice').write_bytes(choice)
        (Path(work) / 'cleanup-release').touch(exist_ok=False)
        sys.exit(0)
    check_recovery()
    assert destination.stat().st_ino == evidence['source'] != evidence['victim']
    if phase == 'verify':
        with member.open('rb') as raw:
            assert choices(raw.fileno()) == [bytes.fromhex(evidence['choice'])] * 3
    elif phase == 'cleanup':
        # The interrupted derivative must not poison the next orphan.
        # Persist an independent zero-link inode, verify its open handle,
        # retire it, and require the original directory on cold reopen.
        probe = root / 'reuse-orphan'
        with probe.open('x+b', buffering=0) as fd:
            assert fd.write(marker) == len(marker)
            os.fsync(fd.fileno())
            probe.unlink()
            sync_directory()
            assert os.fstat(fd.fileno()).st_nlink == 0
            assert os.pread(fd.fileno(), len(marker), 0) == marker
        sync_directory()
    elif phase == 'final':
        with member.open('rb') as raw:
            a, b, w = choices(raw.fileno())
            assert a == b == w and number(a, 8) >= number((Path(work) / 'rename-cleanup.choice').read_bytes(), 8)
else:
    assert phase == 'verify'
    check_recovery()
