#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import json
import mmap
import os
from pathlib import Path
import secrets
import statistics
import subprocess as sp
import tempfile
import time

parser = argparse.ArgumentParser()
parser.add_argument('binary', type=Path)
parser.add_argument('expect', choices=['serial', 'workers'])
parser.add_argument('--damage', action='store_true')
parser.add_argument('--codec', choices=['zstd', 'lz4'])
parser.add_argument('--kill-after-sync', action='store_true')
args = parser.parse_args()
if args.codec and args.damage:
    parser.error('--damage looks for uncompressed payload bytes')
ctl = args.binary.resolve(strict=True)
env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
chunk = 128 * 1024
size = 8 * 1024 * 1024
payload = hashlib.shake_256(b'tidefs mounted scrub wave fixture').digest(size)
if args.codec:
    payload = b''.join(payload[i:i+chunk//4] + b'q' * (3*chunk//4)
                       for i in range(0, size, chunk)) + b'last chunk'
expected_blocks = 65 + int(bool(args.codec))
with tempfile.TemporaryDirectory(prefix='tidefs-scrub-wave-') as scratch:
    scratch = Path(scratch)
    name = 'qasc' + secrets.token_hex(4)
    member, mount = scratch / 'member', scratch / 'mnt'
    with member.open('xb') as f:
        f.truncate(256 << 20)
    mount.mkdir()
    log = scratch / 'mount.log'
    child = None
    is_mounted = lambda: sp.run(['findmnt','-rn','-M',mount],stdout=sp.DEVNULL,timeout=8).returncode == 0

    def cli(*row, expect=0):
        p = sp.run([ctl, *row], env=env, text=True, capture_output=True, timeout=60)
        assert p.returncode == expect, (row, p.stderr, p.stdout)
        return p.stdout

    def scan(expect=0):
        start = time.monotonic()
        report = json.loads(cli('pool','scrub',name,'--json',expect=expect))
        assert report['state_source'] == 'live-owner', report
        return report, 1000 * (time.monotonic() - start)

    def threads():
        names = []
        for path in Path(f'/proc/{child.pid}/task').glob('*/comm'):
            try:
                name = path.read_text().strip()
            except FileNotFoundError:
                continue
            if name.startswith('tidefs-content-'):
                names.append(name)
        return sorted(names)

    def summary(report):
        return tuple(report[k] for k in ('blocks_scanned','blocks_clean','blocks_corrupt','blocks_unreadable','blocks_no_checksum'))

    try:
        cli('pool','create',name,'--file-devices','--no-mount','--devices',member)
        if args.codec:
            cli('pool','set',name,f'compression.algorithm={args.codec}','--devices',member)

        def start_mount(*flags):
            with log.open('wb') as out:
                child = sp.Popen([ctl, 'pool', 'import', name, '--foreground', '--mountpoint', mount,
                                  '--active-worker-limit', '4', *flags, '--devices', member],
                                 stdin=sp.DEVNULL, stdout=out, stderr=sp.STDOUT, env=env)
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline and child.poll() is None:
                if is_mounted():
                    try:
                        cli('pool','status',name)
                        break
                    except AssertionError:
                        pass
                time.sleep(.025)
            else:
                raise AssertionError(log.read_text())
            return child

        child = start_mount()
        assert not threads()
        filename = mount / 'content'
        with filename.open('xb') as f:
            f.write(payload)
            f.flush()
            os.fsync(f.fileno())
        fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
        os.fsync(fd)
        os.close(fd)
        if args.kill_after_sync:
            child.kill()
            assert child.wait(timeout=15) == -9
            if is_mounted():
                sp.run(['umount','--lazy','--no-canonicalize',mount],check=True,timeout=10)
        else:
            cli('pool','export',name)
            assert child.wait(timeout=15) == 0
        if args.codec:
            algorithm = {'zstd': 1, 'lz4': 2}[args.codec]
            with member.open('rb') as backing, mmap.mmap(backing.fileno(),0,access=mmap.ACCESS_READ) as media:
                offset = 0
                encoded_chunks = 0
                while (offset := media.find(b'VFSCHNK1', offset)) >= 0:
                    encoded_chunks += int(media[offset+10:offset+12] == algorithm.to_bytes(2, 'little'))
                    offset += 8
                assert encoded_chunks >= 64, encoded_chunks
        child = start_mount('--read-only')
        assert not threads()
        warm, _ = scan()
        assert warm['pass'] and not warm['repair_attempted'] and warm['blocks_clean'] == expected_blocks, warm
        if not args.codec:
            expected_workers = 2 if args.expect == 'workers' else 0
            assert len(threads()) == expected_workers, threads()
        trials = []
        for _ in range(5):
            same, duration = scan()
            assert summary(same) == summary(warm) and same['pass'], same
            trials.append(round(duration, 3))
        if args.damage:
            indexes = (1, 5)
            with member.open('r+b', buffering=0) as backing, mmap.mmap(backing.fileno(),0) as image:
                positions = []
                for i in indexes:
                    needle = payload[i*chunk + 137:i*chunk + 201]
                    offset = image.find(needle)
                    assert offset >= 0 and image.find(needle, offset+1) == -1, offset
                    positions.append((offset, image[offset]))
                try:
                    for offset,b in positions:
                        image[offset] = b ^ 0x80
                    image.flush()
                    os.fsync(backing.fileno())
                    before = hashlib.sha256(image).hexdigest()
                    report, _ = scan(expect=1)
                    assert not report['pass'] and not report['repair_attempted'] and not report['repair_writeback'], report
                    assert summary(report) == (65,63,0,2,0), report
                    assert [f['block_id']['chunk_index'] for f in report['findings']] == list(indexes), report
                    assert hashlib.sha256(image).hexdigest() == before
                finally:
                    for offset,b in positions:
                        image[offset] = b
                    image.flush()
                    os.fsync(backing.fileno())
            restored, _ = scan()
            assert restored['pass'] and summary(restored) == summary(warm), restored
            assert filename.read_bytes() == payload
        read_ms = None
        if args.codec:
            started = time.monotonic()
            assert filename.read_bytes() == payload
            read_ms = round(1000 * (time.monotonic() - started), 3)
        print(json.dumps({'codec': args.codec, 'owner_killed': args.kill_after_sync,
                          'read_ms': read_ms, 'binary':ctl.name, 'workers':threads(), 'samples_ms':trials, 'p50_ms':round(statistics.median(trials),3), 'damage_tested':args.damage}),flush=True)
    except BaseException:
        if log.exists(): print(log.read_text(), flush=True)
        raise
    finally:
        if child is not None and child.poll() is None:
            p = sp.run([ctl,'pool','export',name],env=env,capture_output=True,timeout=15)
            if p.returncode == 0:
                child.wait(timeout=15)
            else:
                child.kill()
                child.wait(timeout=10)
        if is_mounted():
            sp.run(['umount',mount],check=True,timeout=10)
