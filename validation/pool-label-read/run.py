#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import argparse
import hashlib
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile

MEMBER_SIZE = 64 << 20
LABEL_AREA = 256 << 10
BASE_LABEL_SIZE = 440


def main():
    parser = argparse.ArgumentParser(description='Check ordinary Pool label-read failures.')
    parser.add_argument('tidefsctl', type=Path)
    args = parser.parse_args()
    cli = args.tidefsctl.resolve(strict=True)

    def run(*argv, **env):
        return subprocess.run([cli, *argv], env=dict(os.environ, **env), text=True,
                              capture_output=True, timeout=30)

    def digest(path):
        with path.open('rb') as image:
            return hashlib.file_digest(image, 'sha256').digest()

    with tempfile.TemporaryDirectory(prefix='tidefs-label-read-') as scratch:
        root = Path(scratch)
        hook = root / 'fault.so'
        subprocess.run(['cc', '-shared', '-fPIC', '-Wall', '-Wextra', '-Werror',
                        Path(__file__).with_name('fault.c'), '-o', hook, '-ldl'],
                       check=True, timeout=30)
        blank, member = root / 'blank', root / 'member'
        for path in (blank, member):
            with path.open('xb') as image:
                image.truncate(MEMBER_SIZE)
        pool = 'qalabel' + secrets.token_hex(4)
        create = run('pool', 'create', pool, '--no-mount', '--file-devices', '--devices', member)
        assert create.returncode == 0, create
        before = (digest(blank), digest(member))

        def healthy_scan():
            result = run('pool', 'scan', '--json', '--devices', blank, member)
            assert result.returncode == 0, result
            rows = {r['device_path']: r for r in json.loads(result.stdout)['devices']}
            assert rows[str(blank)]['label_status'] == 'no label', rows
            labeled = rows[str(member)]
            assert labeled['label_valid'] and labeled['pool_name'] == pool, rows
            return labeled['device_guid']

        expected_guid = healthy_scan()
        for faulted, offset, operation in ((blank, 0, 'prefix'), (member, 0, 'prefix'),
                                           (member, BASE_LABEL_SIZE, 'extension'),
                                           (member, MEMBER_SIZE - LABEL_AREA, 'prefix')):
            label_offset = 0 if offset == BASE_LABEL_SIZE else offset
            for output in ((), ('--json',)):
                result = run('pool', 'scan', *output, '--devices', blank, member,
                             LD_PRELOAD=str(hook), TIDEFS_TEST_MEMBER=str(faulted),
                             TIDEFS_TEST_LABEL_OFFSET=str(offset))
                assert 'injected label read EIO\n' in result.stderr, result
                assert result.returncode == 1 and not result.stdout, result
                expected_error = (f'I/O error on {faulted}: read label {operation} '
                                  f'at label offset {label_offset}')
                assert expected_error in result.stderr, result
        assert (digest(blank), digest(member)) == before

        with member.open('r+b') as image:
            image.write(bytes(LABEL_AREA))
        before = (digest(blank), digest(member))
        assert healthy_scan() == expected_guid
        assert (digest(blank), digest(member)) == before
        print('Pool label scan distinguished read failures, blank media and readable backup.')


if __name__ == '__main__':
    main()
