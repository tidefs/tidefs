#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check volume snapshot identity across recreation, rename, promotion or mirror damage."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('binary', type=Path)
case = parser.add_mutually_exclusive_group()
case.add_argument('--expect-name-reuse', action='store_true', help='negative control on the old package')
case.add_argument('--promote-mirror', action='store_true',
                  help='check a mirrored clone after promotion and source snapshot deletion')
case.add_argument('--equal-payload-scrub', action='store_true',
                  help='isolate mirror faults in a file and an equal page shared by a volume and snapshot')
case.add_argument('--rename-boundary', choices=('mounted', 'offline'),
                  help='refuse a 256-byte snapshot component and accept 255 bytes')
args = parser.parse_args()
if not __debug__:
    parser.error('run without -O: assertions check the installed CLI and block I/O')
cli = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
original = b'S' * 4096
modified = b'W' * 4096


def ctl(*args, expected=0):
    p = sp.run([cli, *args], env=env, text=True, capture_output=True, timeout=30)
    assert p.returncode == expected, (args, p)
    return p


def wait_until(predicate, proc, log):
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        assert proc.poll() is None, log.read_text()
        found = predicate()
        if found:
            return found
        time.sleep(.025)
    raise AssertionError(log.read_text())


def stop(proc):
    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=20)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=10)
            raise


def history(root, member):
    pool = 'qasnap' + secrets.token_hex(4)
    mnt = root / 'mount'
    mnt.mkdir()
    source, renamed = f'{pool}/source', f'{pool}/renamed'
    snapshot = f'{source}@saved'
    members = ('--devices', member)
    redundancy = ()
    if args.promote_mirror or args.equal_payload_scrub:
        peer = root / 'peer'
        with peer.open('xb') as f:
            f.truncate(member.stat().st_size)
        members += (peer,)
        redundancy = ('--redundancy', 'replicated=2')
    ctl('pool', 'create', pool, '--no-mount', '--file-devices', *redundancy, *members)
    source_id = json.loads(ctl('volume', 'create', source, '--size', '8M', '--json', *members).stdout)['id']

    @contextmanager
    def imported(phase):
        log = root / (phase + '.owner.log')
        with log.open('wb') as out:
            proc = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mnt,
                             *members], env=env, stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)
        try:
            wait_until(lambda: os.path.ismount(mnt), proc, log)
            yield
            ctl('pool', 'export', pool)
            assert proc.wait(timeout=20) == 0 and not os.path.ismount(mnt), log.read_text()
        finally:
            stop(proc)
            if os.path.ismount(mnt):
                sp.run(['umount', mnt], check=True, timeout=10)

    @contextmanager
    def attach(target):
        log = root / 'attach.log'
        with log.open('wb') as out:
            proc = sp.Popen([cli, 'volume', 'attach', target, '--queue-depth', '8'], env=env,
                            stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT)

        def find_disk():
            p = sp.run([cli, 'pool', 'status', pool, '--json'], env=env, text=True,
                       capture_output=True, timeout=10)
            if p.returncode != 0:
                return None
            for attachment in json.loads(p.stdout).get('block_attachments', []):
                if attachment['volume'] == target.split('/', 1)[1] and attachment.get('device'):
                    disk = Path(attachment['device'])
                    if disk.is_block_device():
                        return disk
            return None

        try:
            disk = wait_until(find_disk, proc, log)
            yield disk
            ctl('volume', 'detach', target)
            assert proc.wait(timeout=20) == 0, log.read_text()
            assert not disk.exists(), disk
        finally:
            stop(proc)

    def write(disk, data, offset=0):
        with disk.open('r+b', buffering=0) as f:
            f.seek(offset)
            assert f.write(data) == len(data)
            os.fsync(f.fileno())

    def read(disk):
        with disk.open('rb', buffering=0) as f:
            return f.read(8192)

    def check(data, disk):
        assert read(disk) == data + bytes(4096), disk

    def describe(target):
        report = json.loads(ctl('snapshot', 'get', target, 'all', '--json').stdout)
        assert report['ok'], report
        return {row['property']: row['value'] for row in report['items']}

    def list_snapshots():
        return ctl('snapshot', 'list', pool).stdout

    def cut(target):
        ctl('snapshot', 'create', target)
        return describe(target)

    def catalog():
        listing = json.loads(ctl('dataset', 'list', '--pool', pool, '--json').stdout)
        return sorted((row['name'], row['id']) for row in listing['items'] if row['name'] != pool)

    if args.equal_payload_scrub:
        page = hashlib.shake_256(b'file and volume scrub control').digest(4096)
        content = mnt / 'content'
        images = (member, peer)

        def locate(path):
            with path.open('rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as media:
                positions = set()
                pos = media.find(page)
                while pos >= 0:
                    positions.add(pos)
                    pos = media.find(page, pos + 1)
                return positions

        def hashes():
            result = []
            for path in images:
                with path.open('rb') as f:
                    result.append(hashlib.file_digest(f, 'sha256').digest())
            return result

        @contextmanager
        def flip(index, start):
            pos = start + 611
            old = page[611:612]
            with images[index].open('r+b', buffering=0) as f:
                assert os.pread(f.fileno(), 1, pos) == old
                try:
                    assert os.pwrite(f.fileno(), bytes([old[0] ^ 128]), pos) == 1
                    os.fsync(f.fileno())
                    damaged = hashes()
                    assert [i for i in range(2) if damaged[i] != baseline[i]] == [index]
                    yield
                    assert hashes() == damaged
                finally:
                    assert os.pwrite(f.fileno(), old, pos) == 1
                    os.fsync(f.fileno())
            assert hashes() == baseline

        def scrub(fault=None, reverse=False):
            scopes = [('pool', pool), ('volume', source), ('snapshot', snapshot)]
            for kind, name in reversed(scopes) if reverse else scopes:
                failed = fault == ('file' if kind == 'pool' else 'volume')
                p = ctl(kind, 'scrub', name, '--json', expected=int(failed))
                result = json.loads(p.stdout)
                assert result['pass'] is (not failed) and result['repair_attempted'] is False, result
                assert result['pool'] == pool and result['state_source'] == 'live-owner', result
                if kind == 'pool':
                    assert result['blocks_scanned'] > 0 and result['blocks_unreadable'] == int(failed), result
                else:
                    assert result['target'] == name, result
                    if failed:
                        assert 'corrupt target copy' in result['scan_error'], result
                    else:
                        assert result['payloads'] == 1 and result['volume_generation'] > 0, result
                        assert (result['snapshot_generation'] is not None) == (kind == 'snapshot'), result

        with imported('file'):
            with content.open('xb', buffering=0) as f:
                assert f.write(page) == len(page)
                os.fsync(f.fileno())
        # Attribute the first occurrence before the volume owns any payload.
        first = [locate(path) for path in images]
        assert all(len(offsets) == 1 for offsets in first), first
        with imported('volume'):
            with attach(source) as disk:
                write(disk, page)
            captured = cut(snapshot)
        with imported('damage'):
            with attach(source) as disk:
                baseline = hashes()
                scrub()
                for index, path in enumerate(images):
                    both = locate(path)
                    assert len(both) == 2 and first[index] < both, (first[index], both)
                    for fault, offsets in [('file', first[index]), ('volume', both - first[index])]:
                        pos, = offsets
                        with flip(index, pos):
                            scrub(fault, reverse=bool(index))
                        scrub()
                        print('ISOLATED-FAULT', index, fault, flush=True)
                check(page, disk)
        with imported('reopened'):
            assert describe(snapshot) == captured and content.read_bytes() == page
            with attach(source) as disk:
                check(page, disk)
                scrub()
        print('EQUAL-PAYLOAD-SCRUB-PASS', source_id, captured['identity.guid'], flush=True)
        return

    if args.promote_mirror:
        clone = f'{pool}/copy'
        far = 4 << 20  # Separate chunk from the page overwritten by the clone.
        saved, later = b'A' * 4096, b'B' * 4096

        def verify_pages(disk, first, distant):
            check(first, disk)
            with disk.open('rb', buffering=0) as f:
                f.seek(far)
                assert f.read(8192) == distant + bytes(4096), disk

        with imported('promote'):
            with attach(source) as disk:
                write(disk, original)
                write(disk, saved, far)
            captured = cut(snapshot)
            ctl('snapshot', 'clone', 'create', clone, snapshot)
            rows = catalog()
            clone_id, = [ident for name, ident in rows if name == clone]
            assert len({clone_id, source_id, captured['identity.guid']}) == 3
            survivors = sorted([(clone, clone_id), (source, source_id)])
            assert rows == sorted(survivors + [(snapshot, captured['identity.guid'])]), rows
            with attach(clone) as disk:
                verify_pages(disk, original, saved)
                write(disk, modified)
                p = ctl('snapshot', 'clone', 'promote', clone, expected=1)
                assert 'actively exported' in p.stderr, p
            with attach(source) as disk:
                verify_pages(disk, original, saved)
                write(disk, later, far)
            p = ctl('snapshot', 'destroy', snapshot, expected=1)
            assert 'retained by published clone or snapshot lineage' in p.stderr, p
            assert catalog() == rows and describe(snapshot) == captured
            ctl('snapshot', 'clone', 'promote', clone)
            assert catalog() == rows
            ctl('snapshot', 'destroy', snapshot)
            assert catalog() == survivors

        with imported('reopened'):
            assert catalog() == survivors
            with attach(source) as disk:
                verify_pages(disk, original, later)
            with attach(clone) as disk:
                verify_pages(disk, modified, saved)
        print('MIRROR-CLONE-PROMOTION-PASS', source_id, clone_id, flush=True)
        return

    if args.rename_boundary:
        offline = args.rename_boundary == 'offline'
        tag = 's' * 247  # renamed@tag fits in 255 bytes; renamed2@tag does not.

        def verify(target):
            rows = catalog()
            expected = [(target, source_id)]
            for suffix, report in (('@saved', first), ('@' + tag, second)):
                expected.append((target + suffix, report['identity.guid']))
                actual = describe(target + suffix)
                assert actual == {**report, 'snapshot.source': target}, actual
            assert rows == sorted(expected), rows
            with attach(target) as disk:
                check(original, disk)

        def refuse(*devices):
            p = ctl('volume', 'rename', source, renamed + '2', *devices, expected=1)
            assert 'dataset catalog error: invalid dataset name' in p.stderr, p
            assert 'failed to export' not in p.stderr, p

        with imported('seed'):
            first = cut(snapshot)
            with attach(source) as disk:
                write(disk, modified)
            second = cut(source + '@' + tag)
            assert first['snapshot.source'] == second['snapshot.source'] == source
            assert first['snapshot.source_guid'] == second['snapshot.source_guid'] == source_id
            assert len({source_id, first['identity.guid'], second['identity.guid']}) == 3
            assert second['state.generation'] > first['state.generation']
            with attach(source) as disk:
                write(disk, original)
            if not offline:
                refuse()
                verify(source)

        if offline:
            refuse(*members)
        with imported('after-refusal'):
            verify(source)
            if not offline:
                ctl('volume', 'rename', source, renamed)
                verify(renamed)

        if offline:
            ctl('volume', 'rename', source, renamed, *members)
        with imported('after-rename'):
            verify(renamed)
            ctl('snapshot', 'rollback', renamed + '@' + tag)
            with attach(renamed) as disk:
                check(modified, disk)
        print('SNAPSHOT-RENAME-BOUNDARY-PASS', args.rename_boundary, flush=True)
        return

    with imported('first'):
        with attach(source) as disk:
            write(disk, original)
        first = cut(snapshot)
        assert 'source@saved' in list_snapshots()
        ctl('snapshot', 'destroy', snapshot)
        assert 'source@saved' not in list_snapshots()
        ctl('snapshot', 'get', snapshot, 'identity.guid', '--json', expected=1)
        with attach(source) as disk:
            write(disk, modified)
        second = cut(snapshot)
        assert second['state.generation'] > first['state.generation']
        ctl('volume', 'rename', source, renamed)
        after_rename = dict(second)
        after_rename['snapshot.source'] = renamed
        assert describe(renamed + '@saved') == after_rename
        assert 'source@saved' not in list_snapshots()
        with attach(renamed) as disk:
            write(disk, original)

    with imported('reopened'):
        assert describe(renamed + '@saved') == after_rename
        ctl('snapshot', 'rollback', renamed + '@saved')
        assert describe(renamed + '@saved') == after_rename
        with attach(renamed) as disk:
            check(modified, disk)
        ctl('snapshot', 'destroy', renamed + '@saved')
        ctl('volume', 'rename', renamed, source)
        third = cut(snapshot)
        assert third['state.generation'] > second['state.generation']
        ctl('snapshot', 'destroy', snapshot)
        assert 'source@saved' not in list_snapshots()

    ids = first['identity.guid'], second['identity.guid'], third['identity.guid']
    assert all(receipt['snapshot.source_guid'] == source_id for receipt in (first, second, third))
    print('SNAPSHOT-IDS', *ids, flush=True)
    assert source_id not in ids, ids
    assert len(set(ids)) == (1 if args.expect_name_reuse else 3), ids
    print('REPRODUCED-SNAPSHOT-ID-REUSE' if args.expect_name_reuse else 'FRESH-SNAPSHOT-IDS-PASS', flush=True)


with tempfile.TemporaryDirectory(prefix='tidefs-volume-snapshot-id-') as scratch:
    root = Path(scratch)
    with (root / 'member').open('xb') as f:
        f.truncate(128 << 20)
    history(root, root / 'member')
