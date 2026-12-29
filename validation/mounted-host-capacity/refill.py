# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run only through the private mount and PID namespace in run.py."""
from contextlib import ExitStack
import errno
import hashlib
import os
import struct
import time


GRAIN = 128 << 10


def contents(name, size):
    return hashlib.shake_256(name.encode()).digest(size)


def put_frame(media, frame):
    if frame < 0 or media[frame:frame + 16] != b'VLOSREC1\x03\0\x01\0\x60\0\0\0' or frame + 96 > len(media):
        return None
    birth, length = struct.unpack_from('<QQ', media, frame + 16)
    end = frame + 96 + length
    if (not birth or end + 128 > len(media) or media[end:end + 8] != b'VLOSEND2'
            or media[end + 16:end + 24] != b'VLOSINT4'):
        return None
    return birth, length, media[frame + 56:frame + 88]


def receipt_locations(media):
    # A retaining fold can move either frame alone. The receipt still
    # names the exact body key and has the next sequence. Never infer
    # authority from a nearby frame or choose between competing copies.
    receipts = {}
    at = 0
    while (at := media.find(b'TFSPRCPT', at)) != -1:
        frame = at - 56
        at += 8
        row = put_frame(media, frame)
        if row is None:
            continue
        sequence, count, _ = row
        body = frame + 96
        if not 68 <= count <= 4096 or media[body:body + 8] not in (b'TFSPRC2\0', b'TFSPRC3\0'):
            continue
        subject = media[body + 8:body + 40], sequence
        generation, payload_len = struct.unpack_from('<Q4xQ', media, body + 48)
        if subject in receipts or not generation:
            receipts[subject] = None
        else:
            receipts[subject] = frame, body + count + 128, generation, payload_len
    return receipts


def occupied_pages(trial, expected, cycle, require):
    """Observe the disposable member, not the allocator's counters.

    This is a structural witness for the uncompressed singleton fixture.
    Only the real importer and scrub decide which roots and bytes are valid.
    """
    member = trial.members['a']
    mount = trial.mounts['a']
    required = {}
    for name, data in expected:
        ino = (mount / name).stat().st_ino
        for i in range(len(data) // GRAIN):
            required[ino, i] = name, hashlib.sha256(data[i * GRAIN:(i + 1) * GRAIN]).digest()
    # One fixed 64 MiB image. Never read or modify the member between
    # the delete barrier and the immediate refill it funds.
    require(member.stat().st_size == 64 << 20, 'changed refill geometry')
    media = member.read_bytes()
    require(len(media) == 64 << 20, 'short refill image')
    receipts = receipt_locations(media)
    locations = {}
    at = 0
    while (at := media.find(b'VFSCHNK1\x06\0\0\0', at)) != -1:
        frame = at - 96
        at += 12
        if at + 32 > len(media):
            break
        ino, version, i, size = struct.unpack_from('<4Q', media, at)
        if (ino, i) not in required or size != GRAIN:
            continue
        name, digest = required[ino, i]
        start = at + 32
        end = start + GRAIN
        if hashlib.sha256(media[start:end]).digest() != digest:
            continue
        # Any duplicate of this exact logical row makes it unsuitable
        # for locating the live bytes. Compaction may leave such copies.
        if (ino, i) in locations:
            locations[ino, i] = None
            continue
        locations[ino, i] = None
        row = put_frame(media, frame)
        if row is None:
            continue
        birth, length, key = row
        receipt = receipts.get((key, birth + 1))
        if length != 44 + size or receipt is None:
            continue
        offset, stop, generation, payload_len = receipt
        if payload_len != length or (offset < end + 128 and stop > frame):
            continue
        locations[ino, i] = dict(file=name, index=i, ino=ino, version=version, start=start,
                                 receipt=offset, birth=birth, generation=generation, key=key.hex(), sha256=digest.hex())
    pages = {}
    for row in locations.values():
        if row is None:
            continue
        # No headers, footer fragments or receipts contribute to the count.
        start = row['start']
        for page in range((start + 4095) // 4096, (start + GRAIN) // 4096):
            require(page not in pages, 'two live chunks share a complete page')
            pages[page] = row
    require(pages, 'no uniquely located live file pages')
    trial.record('member-pages', cycle=cycle, pages=len(pages), chunks=len(required),
                 owner=trial.owners['a'].pid, provider=trial.provider.pid)
    return pages


def require_new_birth(trial, previous, current, cycle, require, kind):
    common = previous.keys() & current.keys()
    require(common, 'no whole member page reused by new file data')
    for page in common:
        old, new = previous[page], current[page]
        require(old['file'] != new['file'] and old['ino'] != new['ino']
                and old['key'] != new['key'] and old['sha256'] != new['sha256']
                and old['birth'] < new['birth'] and old['generation'] < new['generation'],
                f'address {page * 4096} returned without a new body and receipt')
    first = min(common)
    trial.record('member-reuse', cycle=cycle, kind=kind, bytes=len(common) * 4096, address=first * 4096,
                 prior=previous[first], current=current[first])


def exercise(trial, require):
    with ExitStack() as handles:
        return refill(trial, require, handles)


def refill(trial, require, handles):
    mount = trial.mounts['a']
    probe = trial.case == 'reclaim-reuse'
    held = None
    old_pages = {}
    reused_open_file = False
    after = 8
    held_name = f'b0-{after - 1:05d}'
    held_seed = held_name
    files = {}
    stamps = {}

    def verify(tag):
        require(set(os.listdir(mount)) == files.keys(), f'{tag}: wrong names')
        for name, length in files.items():
            path = mount / name
            seed = held_seed if name == held_name else name
            require(path.read_bytes() == contents(seed, length), f'{tag}: wrong contents: {name}')
            if name in stamps:
                require(path.stat().st_mtime_ns == stamps[name], f'{tag}: wrong mtime: {name}')
        trial.record('verified', phase=tag, files=len(files), accepted=sum(files.values()))

    def publish():
        fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def refused(op, name, error):
        if error.errno != errno.ENOSPC:
            raise error
        trial.record('refused', op=op, name=name)
        return False

    def add(name, length, stamp=False):
        start = time.monotonic_ns()
        try:
            fd = os.open(mount / name, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
        except OSError as error:
            return refused('create', name, error)
        files[name] = 0
        complete = True
        try:
            elapsed = time.monotonic_ns() - start
            data = contents(name, length)
            while files[name] < length:
                pos = files[name]
                try:
                    count = os.pwrite(fd, data[pos:pos + GRAIN], pos)
                except OSError as error:
                    complete = refused('write', name, error)
                    break
                require(0 < count <= min(GRAIN, length - pos), f'invalid accepted count: {name}')
                files[name] += count
            if stamp:
                when = 1660000000000000000 + len(files) * 100000
                try:
                    os.utime(fd, ns=(when, when))
                except OSError as error:
                    complete = refused('utime', name, error)
                else:
                    stamps[name] = when
            # Even a partial file must be syncable. ENOSPC is never allowed
            # here, at close, or at the directory barrier for accepted edits.
            if length:
                os.fdatasync(fd)
            trial.record('accepted', name=name, length=files[name], create_ns=elapsed)
        finally:
            os.close(fd)
        return complete

    require(add('protected', GRAIN, True), 'could not seed survivor')
    publish()
    trial.export_reclaim()
    trial.start_peer(False)
    trial.mount('a', 'load')
    verify('seed')
    continuous = trial.case == 'reclaim-live' or probe
    owner, provider = trial.owners['a'], trial.provider
    previous = None
    fills = 8 if continuous else 3
    for cycle in range(fills):
        if cycle:
            survivors = {'protected', held_name} if probe else {'protected'}
            for name in sorted(files.keys() - survivors):
                (mount / name).unlink()
                del files[name]
                stamps.pop(name, None)
            publish()
        # No idle wait, inspection, extra sync or remount after publication.
        for i in range(65):
            if not add(f'b{cycle}-{i:05d}', 8 * GRAIN):
                break
            if probe and i + 1 == after:
                if held is None:
                    held = handles.enter_context((mount / held_name).open('r+b', buffering=0))
                fd = held.fileno()
                before = contents(held_seed, 8 * GRAIN)
                require(os.pread(fd, len(before), 0) == before, 'wrong overwrite predecessor')
                require(os.fstat(fd).st_ino == (mount / held_name).stat().st_ino, 'lost original inode')
                # Only files created after this fsync can witness reuse.
                old_pages = occupied_pages(trial, [(held_name, before)], cycle, require)
                held_seed = f'overwrite-{cycle}'
                image = contents(held_seed, 8 * GRAIN)
                for pos in range(0, len(image), GRAIN):
                    require(os.pwrite(fd, image[pos:pos + GRAIN], pos) == GRAIN, 'short overwrite')
                os.fsync(fd)
                require(os.pread(fd, len(image), 0) == image, 'wrong synced overwrite')
        else:
            raise RuntimeError('no refusal within member capacity')
        publish()
        verify(f'fill-{cycle}')
        accepted = sum(files.values()) - GRAIN
        if probe and cycle:
            accepted -= files[held_name]
        trial.record('fill', cycle=cycle, accepted=accepted)
        if accepted < 32 << 20:
            # Keep the failed image as-is. Finish the recovery check for
            # the accepted prefix instead of deleting it in the next cycle.
            return verify, f'early refusal in cycle {cycle}: {accepted} new bytes'
        for i in range(64):
            if not add(f't{cycle}-{i:05d}', 0, True):
                break
        publish()
        verify(f'full-{cycle}')
        if probe:
            require(owner is trial.owners['a'] and provider is trial.provider and
                    owner.poll() is None and provider.poll() is None, 'restarted owner or provider')
            incoming = ((name, contents(name, length)) for name, length in files.items()
                        if name.startswith(f'b{cycle}-') and name >= f'b{cycle}-{after:05d}' and length)
            current = occupied_pages(trial, incoming, cycle, require)
            if previous is not None:
                require_new_birth(trial, previous, current, cycle, require, 'deleted')
            if old_pages.keys() & current.keys():
                require_new_birth(trial, old_pages, current, cycle, require, 'overwritten')
                reused_open_file = True
            require(os.pread(held.fileno(), 8 * GRAIN, 0) == contents(held_seed, 8 * GRAIN),
                    'overwrite changed while reusing space')
            previous = current
        if not continuous or cycle + 1 == fills:
            if probe:
                handles.close()
            trial.export_reclaim()
            trial.start_peer(False)
            trial.mount('a', f'reopen-{cycle}')
            verify(f'recovered-{cycle}')
    if probe and not reused_open_file:
        return verify, 'no same-fill reuse of an overwritten open file'
    return verify, None
