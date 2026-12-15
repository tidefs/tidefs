#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Measure startup plus first durable write and fail the startup receipt barrier."""

import argparse
from contextlib import ExitStack
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, configure, mounted, require_private_runtime

CHUNK = 128 << 10
OLD = hashlib.shake_256(b'prepay old bytes').digest(4 * CHUNK)
NEW = hashlib.shake_256(b'prepay first replacement').digest(CHUNK)


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def exact_fixture_authority(member):
    # The small unfragmented fixture stays in its first raw append span.
    # Check all three receipt selector copies and walk that span's frames.
    with member.open('rb') as raw:
        slots = []
        for offset in (282624, 286720, 290816):
            raw.seek(offset)
            slots.append(raw.read(216))
        assert slots[0] == slots[1] == slots[2]
        _, birth = struct.unpack_from('<QQ', slots[0])
        raw.seek(294912)
        span = raw.read(8 << 20)
    pos = 0
    ceiling = selected = None
    while span[pos:pos+8] == b'VLOSREC1':
        sequence, size = struct.unpack_from('<QQ', span, pos+16)
        payload = pos + 96
        end = payload + size
        key = span[pos+56:pos+88]
        assert span[end+16:end+24] == b'VLOSINT4'
        if key.startswith(b'TFSPRGHW') and span[payload:payload+8] == b'TFSPGH1\0':
            assert size == 64
            ceiling, = struct.unpack_from('<Q', span, payload + 24)
        if sequence == birth:
            assert span[payload:payload+8] == b'TFSPRC3\0'
            selected, = struct.unpack_from('<Q', span, payload + 48)
        pos = end + 16 + 112
    assert span[pos:pos+96] == bytes(96) and ceiling is not None and selected is not None
    return ceiling, selected


def ticks():
    return list(map(int, Path('/proc/stat').read_text().splitlines()[0].split()[1:9]))


def owner_step(pool, path, *flags):
    assert pool.owner is None and not mounted(pool.mnt)
    with path.open('xb') as log:
        pool.owner = sp.Popen([pool.cli, 'pool', 'import', pool.name, '--foreground', '--devices',
                              pool.member, '--mountpoint', pool.mnt, *flags], stdin=sp.DEVNULL,
                              stdout=log, stderr=sp.STDOUT, env=pool.env)


def failed_start(pool, work):
    arm, held, release = (work / key for key in ('arm', 'held', 'release'))
    os.mkfifo(release, 0o600)
    gate = os.open(release, os.O_RDWR | os.O_NONBLOCK)
    pool.env.update(TIDEFS_TEST_ARM_CEILING_SYNC='1', TIDEFS_TEST_STALL_FAIL_SYNC='1',
                    TIDEFS_TEST_STALL_ARM=str(arm), TIDEFS_TEST_STALL_READY=str(held),
                    TIDEFS_TEST_STALL_RELEASE=str(release))
    log = work / 'failed-start.log'
    owner_step(pool, log, '--options', 'noatime')
    released = False
    try:
        deadline = time.monotonic() + 8
        while not held.exists():
            assert pool.owner.poll() is None and time.monotonic() < deadline, log.read_text()
            assert not mounted(pool.mnt)
            time.sleep(.005)
        assert arm.exists() and not mounted(pool.mnt)
        assert not list(Path('/run/tidefs/pools').glob('*/owner.sock'))
        assert os.write(gate, b'e') == 1
        released = True
        assert pool.owner.wait(timeout=10) != 0
        text = log.read_text()
        assert 'reserve first mounted receipt generation' in text, text
        assert 'Input/output error' in text, text
        assert 'Pool label export withheld' in text, text
        assert not mounted(pool.mnt)
        assert not list(Path('/run/tidefs/pools').glob('*/owner.sock'))
        pool.owner = None
    finally:
        if not released:
            os.write(gate, b'g')
        os.close(gate)


def trial(cli, scratch, mode):
    require_private_runtime()
    configure('one')
    with tempfile.TemporaryDirectory(prefix='receipt-prepay-', dir=scratch) as root, ExitStack() as cleanup:
        work = Path(root)
        pool = Pool(cli, work / 'pool', b's')
        cleanup.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(CHUNK)
        pool.env.pop('TIDEFS_TEST_PREPAY_MOUNT_RECEIPT', None)
        pool.payload = OLD
        pool.seed()
        if mode in ('prepaid', 'readonly', 'fault', 'restart'):
            pool.env['TIDEFS_TEST_PREPAY_MOUNT_RECEIPT'] = '1'
        trace = work / 'marker-appends'
        probe = work / 'stall.so'
        if mode not in ('lazy', 'prepaid') or os.environ.get('TIDEFS_TEST_PREPAY_WITNESS') == '1':
            sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-fPIC', '-shared',
                    '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
            pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                            TIDEFS_TEST_CEILING_APPEND_LOG=str(trace))
        out = {'mode': mode}
        if mode == 'fault':
            failed_start(pool, work)
            assert trace.read_bytes() == b'r'
            out['refused_before_mount'] = True
        elif mode == 'restart':
            prior, selected = exact_fixture_authority(pool.member)
            assert selected <= prior
            pool.mount('first-prepaid', '--options', 'noatime')
            assert trace.read_bytes() == b'r'
            pool.kill()
            one = exact_fixture_authority(pool.member)
            assert one == (prior + 4096, selected), (prior, selected, one)
            pool.mount('second-prepaid', '--options', 'noatime')
            assert trace.read_bytes() == b'rr'
            pool.kill()
            two = exact_fixture_authority(pool.member)
            assert two == (one[0] + 4096, selected), (one, two)
            out.update(ceilings=[prior, one[0], two[0]], selected_generation=selected)
        elif mode == 'readonly':
            before = digest(pool.member)
            pool.mount('readonly', '--read-only')
            assert pool.file.read_bytes() == OLD
            pool.export()
            assert digest(pool.member) == before and not trace.exists()
            out['unchanged_member'] = True
        else:
            before = ticks()
            started = time.monotonic_ns()
            pool.mount('writable', '--options', 'noatime')
            opened = time.monotonic_ns()
            after_mount = trace.stat().st_size if trace.exists() else 0
            with pool.file.open('r+b', buffering=0) as writer:
                assert os.pwrite(writer.fileno(), NEW, CHUNK) == CHUNK
                os.fsync(writer.fileno())
            done = time.monotonic_ns()
            counts = [end - start for start, end in zip(before, ticks())]
            out.update(import_ms=(opened-started)/1e6, first_ms=(done-opened)/1e6,
                       total_ms=(done-started)/1e6, steal_pct=100*counts[7]/max(1,sum(counts)))
            if probe.exists():
                assert trace.read_bytes() == b'r'
                assert after_mount == int(mode == 'prepaid'), after_mount
                out['startup_markers'] = after_mount
            pool.kill()
        pool.env.pop('LD_PRELOAD', None)
        pool.env.pop('TIDEFS_TEST_PREPAY_MOUNT_RECEIPT', None)
        pool.mount('verify', '--read-only')
        expected = OLD if mode in ('fault', 'readonly', 'restart') else OLD[:CHUNK] + NEW + OLD[2*CHUNK:]
        assert pool.file.read_bytes() == expected
        pool.export()
        print(json.dumps(dict(out, exact_reopen=True)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('mode', choices=['lazy', 'prepaid', 'readonly', 'fault', 'restart'])
    args = parser.parse_args()
    trial(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.mode)
