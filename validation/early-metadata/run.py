# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check pressure refusal before admitting an ordinary mounted overwrite."""

import argparse
import errno
import hashlib
import json
import os
import re
import secrets
import subprocess as sp
import tempfile
import time
from pathlib import Path


MARKER = re.compile(r'^QA_RECLAIM_INGRESS (.+)$', re.M)


def run(args, root):
    mount = root / 'mount'
    mount.mkdir()
    member = root / 'member'
    with member.open('xb') as f:
        os.posix_fallocate(f.fileno(), 0, 256 << 20)
        os.fsync(f.fileno())
    name = 'qareclaim' + secrets.token_hex(5)
    env = {k: v for k, v in os.environ.items() if not k.startswith('TIDEFS_') and k != 'LD_PRELOAD'}
    env.update(TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32,
               TIDEFS_CONTENT_CHUNK_SIZE='65536')
    if args.mode != 'control':
        env['TIDEFS_QA_RECLAIM_INGRESS'] = '1'
    if args.mode == 'early':
        env['TIDEFS_QA_EARLY_METADATA'] = '1'
    owner = None
    log = root / 'owner.log'

    def ctl(*argv):
        return sp.run([args.cli, 'pool', *argv], env=env, stdin=sp.DEVNULL,
                      capture_output=True, check=True, timeout=30)

    def start(read_only=False):
        nonlocal owner
        with log.open('ab') as out:
            flags = ['--read-only'] if read_only else []
            owner = sp.Popen([args.cli, 'pool', 'import', name, '--foreground', '--mountpoint',
                              mount, '--coherency', 'strict', '-o', 'noatime', *flags, '--devices', member],
                             env=env, stdin=sp.DEVNULL, stdout=out, stderr=out)
        deadline = time.monotonic() + 15
        while not mount.is_mount():
            assert owner.poll() is None and time.monotonic() < deadline
            time.sleep(.025)

    def kill_owner():
        nonlocal owner
        owner.kill()
        assert owner.wait(timeout=15) == -9
        owner = None
        sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)

    try:
        ctl('create', name, '--no-mount', '--file-devices', '--devices', member)
        start()
        guard_bytes = b'durable unrelated guard'
        with (mount / 'guard').open('xb', buffering=0) as guard:
            assert guard.write(guard_bytes) == len(guard_bytes)
            os.fsync(guard.fileno())
        path = mount / 'target'
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600)
        cut = False
        try:
            started = time.monotonic()
            durations = []
            accepted = 0
            refused = 0
            resumed = 0
            expected = None
            for i in range(args.count):
                payload = hashlib.shake_256(f'overwrite-{i}'.encode()).digest(args.size)
                attempt_started = time.monotonic()
                for attempt in range(1 + args.retries):
                    try:
                        written = os.pwrite(fd, payload, 0)
                    except OSError as error:
                        if args.mode == 'control' or error.errno != errno.EAGAIN:
                            raise
                        refused += 1
                        assert expected is not None
                        assert os.pread(fd, args.size, 0) == expected, 'refusal changed live bytes'
                        assert os.fstat(fd).st_size == len(expected), 'refusal changed EOF'
                        if attempt < args.retries:
                            time.sleep(.025)
                    else:
                        assert written == len(payload), (i, attempt, written)
                        os.fsync(fd)
                        durations.append(time.monotonic() - attempt_started)
                        accepted += 1
                        resumed += attempt != 0
                        expected = payload
                        break
                else:
                    break
            trace = log.read_text()
            probes = MARKER.findall(trace)
            batches = re.findall(r'^QA_EARLY_METADATA (.+)$', trace, re.M)
            if args.mode == 'trial':
                assert refused > 0 and probes, 'no bounded admission refusal'
            elif args.mode == 'control':
                assert not refused and not probes and not batches and accepted == args.count
            else:
                assert batches and any(row.startswith('true ') for row in batches), batches
            print('admission', json.dumps({'mode': args.mode, 'overwrite_bytes': args.size,
                  'writes': accepted, 'refusals': refused, 'resumed_writes': resumed,
                  'p95_ms': round(sorted(durations)[(95 * len(durations) - 1) // 100] * 1000, 3),
                  'elapsed_ms': round((time.monotonic() - started) * 1000, 3),
                  'probes': probes, 'batches': batches,
                  'prefix_refusals': re.findall(r'^QA_EARLY_METADATA_NO_PREFIX (.+)$', trace, re.M)}), flush=True)
            # Keep the descriptor open through the cut so close cannot rescue a sync.
            kill_owner()
            cut = True
        finally:
            try:
                os.close(fd)
            except OSError as error:
                if not cut or error.errno != errno.ENOTCONN:
                    raise
        for read_only in (True, False):
            start(read_only)
            assert path.read_bytes() == expected
            assert (mount / 'guard').read_bytes() == guard_bytes
            ctl('export', name)
            assert owner.wait(timeout=15) == 0
            owner = None
        print('exact read-only and writable imports', flush=True)
    except BaseException:
        if log.exists():
            print(log.read_text()[-8000:], flush=True)
        raise
    finally:
        if owner is not None and owner.poll() is None:
            owner.kill()
            owner.wait(timeout=15)
        if mount.is_mount():
            sp.run(['umount', '--lazy', '--no-canonicalize', mount], check=True, timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('scratch', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('mode', choices=('control', 'trial', 'early'))
    parser.add_argument('size', type=int, choices=(4096, 131072))
    parser.add_argument('count', type=int, choices=range(1, 257), metavar='1..256')
    parser.add_argument('retries', type=int, choices=(0, 8))
    args = parser.parse_args()
    assert os.geteuid() == 0 and os.stat('/proc/self/ns/mnt').st_ino != os.stat('/proc/1/ns/mnt').st_ino
    assert args.scratch.is_mount() and Path('/run/tidefs').is_mount()
    assert not list(Path('/sys/fs/fuse/connections').iterdir())
    with tempfile.TemporaryDirectory(prefix='early-metadata.', dir=args.scratch) as root:
        run(args, Path(root))
    assert not list(Path('/sys/fs/fuse/connections').iterdir())


if __name__ == '__main__':
    main()
