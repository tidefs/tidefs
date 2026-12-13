#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess as sp
import tempfile
import time


def run(cli, count):
    with tempfile.TemporaryDirectory(prefix='tidefs-offline-list-') as scratch:
        root = Path(scratch)
        members = [root / f'member-{n}' for n in range(count)]
        for path in members:
            with path.open('xb') as image:
                image.truncate(128 << 20)
        pool = 'qalist' + secrets.token_hex(4)
        env = dict(os.environ, TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='42' * 32)
        devices = ('--devices', *members)
        mount = root / 'mount'
        mount.mkdir()

        def ctl(*args, prefix=(), status=0):
            p = sp.run([*prefix, cli, *args], env=env, text=True, capture_output=True, timeout=30)
            assert p.returncode == status, p
            return p

        def hashes():
            result = []
            for path in members:
                with path.open('rb') as image:
                    result.append(hashlib.file_digest(image, 'sha256').digest())
            return result

        @contextmanager
        def imported(*flags):
            log = root / 'owner.log'
            with log.open('wb') as out:
                owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', *flags,
                                  '--mountpoint', mount, *devices], env=env,
                                 stdout=out, stderr=sp.STDOUT)
            try:
                deadline = time.monotonic() + 15
                while (not os.path.ismount(mount) and owner.poll() is None
                       and time.monotonic() < deadline):
                    time.sleep(.025)
                assert os.path.ismount(mount), log.read_text()
                yield
                ctl('pool', 'export', pool)
                assert owner.wait(timeout=15) == 0
            finally:
                if owner.poll() is None:
                    owner.kill()
                    owner.wait(timeout=15)
                if os.path.ismount(mount):
                    sp.run(['umount', mount], check=True, timeout=15)

        policy = 'single' if count == 1 else 'replicated=2'
        ctl('pool', 'create', pool, '--no-mount', '--file-devices', '--redundancy', policy, *devices)
        with imported():
            ctl('filesystem', 'create', f'{pool}/data', '--no-mount')
            ctl('volume', 'create', f'{pool}/disk', '--size', '8M')

        before = hashes()
        for surface, expected in (
            ('dataset', {pool, f'{pool}/data', f'{pool}/disk'}),
            ('filesystem', {pool, f'{pool}/data'}),
            ('volume', {f'{pool}/disk'}),
        ):
            trace = root / f'{surface}.trace'
            prefix = ('strace', '-f', '-yy', '-o', trace, '-e',
                      'trace=open,openat,openat2,write,writev,pwrite64,pwritev,pwritev2,fsync,fdatasync')
            named = ('--pool', pool) if surface != 'dataset' else ()
            result = ctl(surface, 'list', *named, '--json', *devices, prefix=prefix)
            rows = json.loads(result.stdout)['items']
            assert {r['name'] for r in rows} == expected, rows
            assert all(r['mountpoint'] is None for r in rows), rows
            member_calls = [row for row in trace.read_text().splitlines()
                            if any(str(path) in row for path in members)]
            assert any('O_RDONLY' in row for row in member_calls), member_calls
            assert not any('O_RDWR' in row or 'O_WRONLY' in row for row in member_calls), member_calls
            assert hashes() == before

        with imported('--read-only'):
            result = ctl('filesystem', 'list', '--pool', pool, '--json', *devices)
            rows = json.loads(result.stdout)['items']
            assert any(r['name'] == pool and r['mountpoint'] == str(mount) for r in rows), rows
            # Hide only the live routing directory from this invocation.
            # The real read-only owner still holds the Pool's import record.
            hidden = root / 'empty'
            hidden.mkdir()
            prefix = ('unshare', '--mount', '--propagation', 'private', 'sh', '-ec',
                      'mount --bind "$1" /run/tidefs/pools; shift; exec "$@"', 'sh', hidden)
            result = ctl('dataset', 'list', '--pool', pool, '--json', *devices, prefix=prefix, status=1)
            refused = json.loads(result.stdout)
            assert refused['ok'] is False and 'items' not in refused, refused
            assert os.path.ismount(mount)
        assert hashes() == before
        print(f'{count} member(s): catalogs exact and read-only; live owner routed or respected.')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='Check nonwriting offline dataset listing.')
    parser.add_argument('tidefsctl', type=Path)
    cli = parser.parse_args().tidefsctl.resolve(strict=True)
    for count in (1, 2):
        run(cli, count)
