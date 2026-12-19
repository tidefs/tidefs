#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check attached-dataset overwrite and invalidation on a live FUSE mount."""

import argparse
from contextlib import ExitStack
import errno
import json
import os
from pathlib import Path
from subprocess import run
import tempfile

from sibling_scan import WIDTH, mounted, mounts, status
from warm_timing import scan


PAGE = 4096
OFFSETS = tuple((64 + (23 * i) % 32) * PAGE for i in range(32))
LABELS = ('grow', 'append', 'shrink', 'large')


def read_at(fd, expected, offset=0):
    os.posix_fadvise(fd, offset, len(expected), os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, len(expected), offset) == expected, offset


def invalidating_write(pool, path, body, label):
    with path.open('rb', buffering=0) as reader, path.open('r+b', buffering=0) as writer:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        read_at(fd, body)
        before, rows = status(pool)
        assert rows[1]['mount_residency']['whole_files'] == 1, rows
        if label == 'grow':
            assert os.pwrite(writer.fileno(), b'grow', len(body) + PAGE) == 4
            body += bytes(PAGE) + b'grow'
        elif label == 'append':
            with path.open('ab', buffering=0) as append:
                assert append.write(b'append') == 6
                os.fsync(append.fileno())
            body += b'append'
        elif label == 'shrink':
            writer.truncate(WIDTH // 2)
            body = body[:WIDTH // 2]
        else:
            payload = b'!' * (17 * 1024)
            assert os.pwrite(writer.fileno(), payload, PAGE) == len(payload)
            body = body[:PAGE] + payload + body[PAGE+len(payload):]
        os.fsync(writer.fileno())
        after, final = status(pool, include_uncharged=True)
        assert before['import_id'] == after['import_id'] and rows[0] == final[0]
        assert final[1]['retained_bytes'] == 0 and 'mount_residency' not in final[1], final[1]
        a, b = rows[1]['mount_activity'], final[1]['mount_activity']
        assert b['file_refreshes'] == a['file_refreshes'] and b['invalidations'] == a['invalidations'] + 1, (a, b)
        read_at(fd, body)
        assert os.pread(fd, 1, len(body)) == b''
    print(json.dumps(dict(guard=label, invalidated=1, size=len(body))), flush=True)
    return body


def packed_write(pool, path, body, refresh):
    with path.open('rb', buffering=0) as reader, path.open('r+b', buffering=0) as writer:
        fd = reader.fileno()
        os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
        for _ in range(3):
            for offset in OFFSETS:
                read_at(fd, body[offset:offset+PAGE], offset)
        start, rows = status(pool)
        old = rows[1]['mount_activity']
        assert rows[1]['mount_residency']['windows'] == len(OFFSETS), rows[1]
        for offset, payload in ((17 * PAGE + 29, b'disjoint'), (OFFSETS[7] + 29, b'overlap')):
            assert os.pwrite(writer.fileno(), payload, offset) == len(payload)
            os.fsync(writer.fileno())
            body = body[:offset] + payload + body[offset+len(payload):]
            _, current = status(pool, include_uncharged=True)
            assert current[1]['retained_bytes'] == (rows[1]['retained_bytes'] if refresh else 0), current[1]
        for offset in OFFSETS:
            read_at(fd, body[offset:offset+PAGE], offset)
        after, current = status(pool, include_uncharged=True)
        assert start['import_id'] == after['import_id'] and rows[0] == current[0]
        new = current[1]['mount_activity']
        assert new['window_hits'] - old['window_hits'] == (len(OFFSETS) if refresh else 0), new
        assert new['window_refreshes'] - old['window_refreshes'] == int(refresh), new
        assert new['window_refresh_bytes'] - old['window_refresh_bytes'] == (len(b'overlap') if refresh else 0), new
    print(json.dumps(dict(packed=True, retained=refresh, window_hits=new['window_hits']-old['window_hits'])), flush=True)
    return body


def main(cli, scratch, refresh):
    scan.require_private_runtime()
    scan.configure('one')
    witness = scan.data(10)
    bodies = {key: scan.data(i) for i, key in enumerate(LABELS)}
    bodies['packed'] = b''.join(scan.data(i + 11) for i in range((1 << 20) // WIDTH))
    with tempfile.TemporaryDirectory(prefix='child-overwrite-guards-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = scan.Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        child, duplicate = work / 'child', work / 'duplicate'
        child.mkdir()
        duplicate.mkdir()

        def detach():
            if mounted(child):
                run(['umount', '--lazy', '--no-canonicalize', child], check=True, timeout=10)

        stack.callback(detach)
        pool.seed()
        pool.mount('create-child')
        dataset = pool.name + '/child'
        pool.ctl('dataset', 'create', 'filesystem', dataset, '--no-mount')
        pool.export()
        with mounts(pool, child, 'seed-guards') as (root, attached):
            (root / 'witness').write_bytes(witness)
            for name, body in bodies.items():
                (attached / name).write_bytes(body)
        for name in (*LABELS, 'packed'):
            with mounts(pool, child, name) as (root, attached):
                if name == 'grow':
                    result = run([cli, 'filesystem', 'mount', dataset, duplicate], env=pool.env,
                                 capture_output=True, text=True, timeout=5)
                    assert result.returncode != 0 and 'already mounted' in result.stderr, result
                    assert duplicate.stat().st_dev != attached.stat().st_dev
                with (root / 'witness').open('rb', buffering=0) as reader:
                    os.posix_fadvise(reader.fileno(), 0, 0, os.POSIX_FADV_RANDOM)
                    read_at(reader.fileno(), witness)
                    if name == 'packed':
                        bodies[name] = packed_write(pool, attached / name, bodies[name], refresh)
                    else:
                        bodies[name] = invalidating_write(pool, attached / name, bodies[name], name)
        with mounts(pool, child, 'verify', ro=True) as (root, attached):
            assert (root / 'witness').read_bytes() == witness
            for name, body in bodies.items():
                assert (attached / name).read_bytes() == body, name
            try:
                with (attached / 'packed').open('r+b', buffering=0):
                    raise AssertionError('read-only child accepted a write open')
            except OSError as error:
                assert error.errno == errno.EROFS, error
    print(json.dumps(dict(duplicate_refused=True, verified_files=1 + len(bodies))), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--expect-child-refresh', action='store_true')
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    main(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.expect_child_refresh)
