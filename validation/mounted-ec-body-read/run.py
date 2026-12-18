#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Verify live file-body damage and exact recovery on a complete raw 2+1 FUSE mount."""
import argparse
import errno
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import struct
import subprocess as sp
import tempfile
import time


def run(cli, row, control, profile, cold):
    point = row / 'mount'
    point.mkdir()
    name = 'qaecbody' + secrets.token_hex(4)
    env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='63' * 32,
               TIDEFS_CONTENT_CHUNK_SIZE=str(128 << 10))
    env.pop('LD_PRELOAD', None)
    payload = hashlib.shake_256(b'mounted file body authority').digest(128 << 10)
    images = [row / f'member-{n}' for n in range(3)]
    members = []
    owner = None

    def ctl(*args):
        result = sp.run([cli, 'pool', *args], env=env, timeout=30,
                        stdout=sp.PIPE, stderr=sp.STDOUT)
        assert result.returncode == 0, (args, result.stdout.decode())
        return result.stdout

    def mounted():
        return sp.run(['findmnt', '-rn', '-M', point], timeout=5,
                      stdout=sp.DEVNULL).returncode == 0

    def start(phase, ro=False, refuse=False):
        nonlocal owner
        with (row / f'{phase}.log').open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', name, '--foreground', '--mountpoint', point,
                              '--options', 'noatime', '--coherency', profile, *(['--read-only'] if ro else []),
                              '--devices', *members], env=env, stdin=sp.DEVNULL,
                             stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 30
        while time.monotonic() < until:
            status = owner.poll()
            if status is not None:
                detail = (row / f'{phase}.log').read_text()
                assert refuse and status != 0 and not mounted(), detail
                assert 'open store:' in detail and any(cause in detail for cause in (
                    'erasure', 'checksum mismatch', 'integrity trailer', 'placement receipt',
                )), detail
                return
            if mounted():
                assert not refuse, (row / f'{phase}.log').read_text()
                return
            time.sleep(.025)
        raise AssertionError((row / f'{phase}.log').read_text())

    def stop():
        nonlocal owner
        ctl('export', name)
        assert owner.wait(timeout=30) == 0
        owner = None

    def exact(error=None):
        fd = os.open(point / 'witness', os.O_RDONLY | os.O_DIRECT)
        try:
            with mmap.mmap(-1, 4096) as buf:
                for at in range(0, len(payload), len(buf)):
                    buf[:] = b'!' * len(buf)
                    try:
                        count = os.preadv(fd, [buf], at)
                    except OSError as exc:
                        assert exc.errno == error, exc
                        assert buf[:] == b'!' * len(buf)
                    else:
                        assert error is None, (count, at)
                        assert count == len(buf) and buf[:] == payload[at:at + len(buf)]
        finally:
            os.close(fd)

    def scrub(clean):
        report = sp.run([cli, 'pool', 'scrub', name, '--json'], env=env, timeout=30,
                        capture_output=True)
        assert report.returncode == (0 if clean else 1), report.stderr
        data = json.loads(report.stdout)
        assert data['state_source'] == 'live-owner' and data['pass'] is clean, data
        assert not data['repair_attempted'] and not data['repair_writeback'], data
        if not clean:
            assert data['blocks_unreadable'] + data['blocks_corrupt'] > 0, data

    def shard_record(logical):
        rows = []
        for image, dev in zip(images, members):
            with image.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                needle = payload[logical:logical + 128]
                offset = media.find(needle)
                if offset < 0:
                    continue
                assert media.find(needle, offset + 1) == -1, (image, logical)
                frame = offset - (logical + 44) % ((len(payload) + 44) // 2) - 96
                header = media[frame:frame + 96]
                assert header[:8] == b'VLOSREC1' and struct.unpack_from('<HHH', header, 8) == (3, 1, 96)
                stored = struct.unpack_from('<Q', header, 24)[0]
                assert stored == (len(payload) + 44) // 2
                footer = frame + 96 + stored
                assert media[footer:footer + 8] == b'VLOSEND2'
                trailer = footer + 16
                assert media[trailer:trailer + 8] == b'VLOSINT4'
                rows.append(((dev, offset, needle[0]), (dev, trailer, media[trailer])))
        assert len(rows) == 1, rows
        return rows[0]

    def manifest_byte():
        rows = []
        for image, dev in zip(images, members):
            with image.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                for magic in (b'VFSCMAN1', b'VFSCMAN2'):
                    pos = media.find(magic)
                    if (pos >= 96 and media[pos - 96:pos - 88] == b'VLOSREC1'
                        and struct.unpack_from('<QI', media, pos + 28) == (len(payload), len(payload))):
                        assert media.find(magic, pos + 1) == -1, image
                        rows.append((dev, pos, media[pos]))
        assert len(rows) == 1, rows
        return rows[0]

    def receipt_byte():
        # The fixture has exactly one full file chunk. Distinguish its three
        # identical copies from smaller metadata/manifest receipts.
        found = []
        for image, dev in zip(images, members):
            with image.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                current = []
                pos = -1
                while (pos := media.find(b'TFSPRC3\0', pos + 1)) >= 0:
                    if (media[pos - 96:pos - 88] == b'VLOSREC1'
                        and struct.unpack_from('<QIH', media, pos + 60)[:2]
                            == (len(payload) + 44, (len(payload) + 44) // 2)
                        and struct.unpack_from('<H', media, pos + 104)[0] == 3):
                        current.append((dev, pos, media[pos], media[pos:pos + 106]))
                assert len(current) == 1, (image, current)
                found.extend(current)
        assert len({receipt for *_, receipt in found}) == 1
        return found[0][:3]

    def change(site, original, new):
        member, offset, byte = site
        fd = os.open(member, os.O_RDWR | os.O_CLOEXEC)
        try:
            assert os.pread(fd, 1, offset) == bytes([byte ^ original])
            assert os.pwrite(fd, bytes([byte ^ new]), offset) == 1
            os.fsync(fd)
        finally:
            os.close(fd)

    def hashes():
        result = []
        for member in members:
            with open(member, 'rb', buffering=0) as f:
                result.append(hashlib.file_digest(f, 'sha256').hexdigest())
        return result

    def unchanged(check):
        before = hashes()
        check()
        assert hashes() == before

    def check_cold(first, second, trailer, receipt, pristine):
        manifest = manifest_byte()
        start('healthy', ro=True)
        unchanged(exact)
        unchanged(lambda: scrub(True))
        stop()
        assert hashes() == pristine
        change(first, 0, 1)
        damaged = hashes()
        start('cold-one', ro=True, refuse=control)
        if not control:
            unchanged(exact)
            unchanged(lambda: scrub(False))
            stop()
        assert hashes() == damaged
        print('COLD-ONE-REFUSED' if control else 'COLD-ONE-EXACT-SCRUB-DAMAGE', flush=True)

        start('writable-one', refuse=True)
        print('WRITABLE-ONE-REFUSED', flush=True)
        assert hashes() == damaged
        for name_of_fault, fault in (('TWO', second), ('TRAILER', trailer),
                                     ('RECEIPT', receipt), ('MANIFEST', manifest)):
            change(fault, 0, 1)
            unchanged(lambda: start('cold-' + name_of_fault.lower(), ro=True, refuse=True))
            change(fault, 1, 0)
            assert hashes() == damaged
            print(f'COLD-{name_of_fault}-REFUSED', flush=True)
        change(first, 1, 0)

        start('restored', ro=True)
        unchanged(exact)
        unchanged(lambda: scrub(True))
        stop()
        assert hashes() == pristine
        print('RESTORED-COLD-EXACT', flush=True)

    try:
        for image in images:
            with image.open('xb') as backing:
                backing.truncate(64 << 20)
            members.append(sp.check_output(['losetup', '--find', '--show', image], text=True, timeout=10).strip())
        sp.run(['udevadm', 'settle', '--timeout=10'], check=True, timeout=12)
        print(ctl('create', name, '--no-mount', '--redundancy', 'erasure=2+1',
                  '--devices', *members).decode(), end='', flush=True)
        start('seed')
        with (point / 'witness').open('xb') as f:
            assert f.write(payload) == len(payload)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(point, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)
        stop()
        (first, trailer), (second, _) = shard_record(2048), shard_record((64 << 10) + 2048)
        assert first[0] != second[0], (first, second)
        receipt = receipt_byte()
        pristine = hashes()
        if cold:
            check_cold(first, second, trailer, receipt, pristine)
            return
        start('readonly', ro=True)
        unchanged(exact)
        unchanged(lambda: scrub(True))
        print('HEALTHY-READ-EXACT', flush=True)
        change(first, 0, 1)
        unchanged(lambda: exact(errno.EIO if control else None))
        print('ONE-SHARD-' + ('EIO' if control else 'EXACT'), flush=True)
        unchanged(lambda: scrub(False))
        print('SCRUB-REPORTS-DAMAGE', flush=True)
        change(second, 0, 1)
        unchanged(lambda: exact(errno.EIO))
        print('TWO-SHARDS-EIO', flush=True)
        change(second, 1, 0)
        change(trailer, 0, 1)
        unchanged(lambda: exact(errno.EIO))
        print('BODY-AND-TRAILER-EIO', flush=True)
        change(trailer, 1, 0)
        change(receipt, 0, 1)
        unchanged(lambda: exact(errno.EIO))
        print('BODY-AND-RECEIPT-EIO', flush=True)
        change(receipt, 1, 0)
        change(first, 1, 0)
        unchanged(exact)
        stop()
        start('reopen', ro=True)
        exact()
        stop()
        assert hashes() == pristine
        print('COLD-REOPEN-EXACT', flush=True)
    except BaseException:
        for log in sorted(row.glob('*.log')):
            print(f'{log.name}:\n{log.read_text()}', flush=True)
        raise
    finally:
        if mounted():
            sp.run(['umount', '--lazy', '--no-canonicalize', point], check=True, timeout=15)
        if owner is not None and owner.poll() is None:
            owner.terminate()
            try:
                owner.wait(timeout=10)
            except sp.TimeoutExpired:
                owner.kill()
                owner.wait(timeout=10)
        for member in reversed(members):
            sp.run(['losetup', '--detach', member], check=True, timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('work', type=Path)
    parser.add_argument('profile', choices=('strict', 'writeback'))
    parser.add_argument('--control', action='store_true')
    parser.add_argument('--cold', action='store_true', help='damage the body before read-only import')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='mounted-ec-body-', dir=args.work) as temp:
        run(args.cli.resolve(strict=True), Path(temp), args.control, args.profile, args.cold)


if __name__ == '__main__':
    main()
