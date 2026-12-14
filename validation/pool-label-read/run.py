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
    parser.add_argument('--diagnostics', action='store_true',
                        help='also check diag --devices (requires a diagnostics-enabled CLI)')
    args = parser.parse_args()
    cli = args.tidefsctl.resolve(strict=True)

    def run(*argv, **env):
        return subprocess.run([cli, *argv], env=dict(os.environ, **env), text=True,
                              capture_output=True, timeout=30)

    def digest(path):
        with path.open('rb') as image:
            return hashlib.file_digest(image, 'sha256').digest()

    def refusal(result, as_json, stderr=''):
        assert result.returncode == 1, result
        if not as_json:
            assert not result.stdout, result
            return result.stderr
        assert result.stderr == stderr, result
        report = json.loads(result.stdout)
        error = report['error']
        assert isinstance(error, str) and error, report
        assert report == {'ok': False, 'command': 'pool', 'operation': 'scan',
                          'error': error}, report
        return error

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
        invalid_paths = [root / os.fsdecode(b'encoding-' + suffix)
                         for suffix in (b'\xfe', b'\xff')]
        invalid_paths[0].symlink_to(blank)
        invalid_paths[1].symlink_to(member)
        result = run('pool', 'scan', '--json', '--devices', member, invalid_paths[0])
        error = refusal(result, True)
        assert r'encoding-\xfe' in error.lower(), result
        assert 'cannot represent a non-UTF-8 path in JSON' in error, result
        result = run('pool', 'scan', '--json', '--devices', *invalid_paths)
        assert 'cannot represent a non-UTF-8 path in JSON' in refusal(result, True), result
        assert (digest(blank), digest(member)) == before

        utf8_alias = root / 'encoding-\ufffd'
        utf8_alias.symlink_to(member)
        result = run('pool', 'scan', '--json', '--devices', utf8_alias)
        assert result.returncode == 0, result
        row, = json.loads(result.stdout)['devices']
        assert row['device_path'] == str(utf8_alias) and row['device_guid'] == expected_guid, row

        member_alias = root / 'member-alias'
        member_alias.symlink_to(member)
        aliased = run('pool', 'scan', '--json', '--devices', member_alias)
        assert aliased.returncode == 0, aliased
        row, = json.loads(aliased.stdout)['devices']
        assert row['device_path'] == str(member_alias), row
        assert row['device_guid'] == expected_guid and row['label_valid'], row
        assert row['device_backing'] == 'regular-file-dev' and row['size_bytes'] == MEMBER_SIZE, row

        hard_link = root / 'member-hard-link'
        hard_link.hardlink_to(member)
        for repeated in (member, member_alias, hard_link):
            for output in ((), ('--json',)):
                result = run('pool', 'scan', *output, '--devices', blank, member, repeated)
                assert f'{member} and {repeated} name the same Pool member backing' in refusal(result, bool(output)), result
        assert healthy_scan() == expected_guid
        assert (digest(blank), digest(member)) == before

        fifo, fifo_alias = root / 'fifo', root / 'fifo-alias'
        os.mkfifo(fifo)
        fifo_alias.symlink_to(fifo)
        directory = root / 'directory'
        directory.mkdir()
        for invalid_path in (fifo, fifo_alias, directory):
            for output in ((), ('--json',)):
                result = run('pool', 'scan', *output, '--devices', member, invalid_path)
                error = refusal(result, bool(output))
                assert f'I/O error on {invalid_path}: open:' in error, result
                assert 'block device or regular file' in error, result
        assert (digest(blank), digest(member)) == before

        for faulted, offset, operation in ((blank, 0, 'prefix'), (member, 0, 'prefix'),
                                           (member, BASE_LABEL_SIZE, 'extension'),
                                           (member, MEMBER_SIZE - LABEL_AREA, 'prefix')):
            label_offset = 0 if offset == BASE_LABEL_SIZE else offset
            for output in ((), ('--json',)):
                result = run('pool', 'scan', *output, '--devices', blank, member,
                             LD_PRELOAD=str(hook), TIDEFS_TEST_MEMBER=str(faulted),
                             TIDEFS_TEST_LABEL_OFFSET=str(offset))
                assert 'injected label read EIO\n' in result.stderr, result
                expected_error = (f'I/O error on {faulted}: read label {operation} '
                                  f'at label offset {label_offset}')
                assert expected_error in refusal(result, bool(output), 'injected label read EIO\n'), result
        assert (digest(blank), digest(member)) == before

        if args.diagnostics:
            control = run('diag', '--json', '--devices', member)
            assert control.returncode == 0 and not control.stderr, control
            expected = json.loads(control.stdout)['pools']['entries']
            assert len(expected) == 1 and expected[0]['name'] == pool, control
            for paths in ((blank, member), (member, blank)):
                result = run('diag', '--json', '--devices', *paths,
                             LD_PRELOAD=str(hook), TIDEFS_TEST_MEMBER=str(blank),
                             TIDEFS_TEST_LABEL_OFFSET='0')
                assert result.returncode == 0 and result.stderr == 'injected label read EIO\n', result
                pools = json.loads(result.stdout)['pools']
                assert pools['availability'] == 'limited' and pools['entries'] == expected, pools
                assert '1 supplied device could not be opened or read' in pools['note'], pools
                assert str(root) not in json.dumps(pools), pools
            assert (digest(blank), digest(member)) == before

        backup_offset = MEMBER_SIZE - LABEL_AREA

        def flip_checksum(label_offset):
            with member.open('r+b') as image:
                checksum = label_offset + BASE_LABEL_SIZE - 32
                image.seek(checksum)
                original = image.read(1)[0]
                image.seek(checksum)
                image.write(bytes([original ^ 1]))

        flip_checksum(0)
        assert healthy_scan() == expected_guid
        flip_checksum(backup_offset)
        damaged = (digest(blank), digest(member))
        text = run('pool', 'scan', '--devices', member)
        invalid = 'invalid TideFS label at offset 0: checksum mismatch'
        assert text.returncode == 0 and f'label: {invalid}' in text.stdout, text
        assert 'pool_guid=' not in text.stdout and 'device_guid=' not in text.stdout, text
        scan = run('pool', 'scan', '--json', '--devices', blank, member)
        assert scan.returncode == 0, scan
        rows = {r['device_path']: r for r in json.loads(scan.stdout)['devices']}
        assert rows[str(blank)]['label_status'] == 'no label', rows
        rejected = rows[str(member)]
        assert rejected['label_status'] == invalid and not rejected['label_valid'], rejected
        assert not rejected['has_tidefs_label'], rejected
        assert rejected['pool_guid'] is None and rejected['device_guid'] is None, rejected
        assert (digest(blank), digest(member)) == damaged
        flip_checksum(0)
        flip_checksum(backup_offset)
        assert (digest(blank), digest(member)) == before

        # A V1 field rejected before checksum verification is still label
        # evidence, but only a verified copy can supply an identity.
        pool_state_offset = 297
        for offset in (0, backup_offset):
            with member.open('r+b') as image:
                image.seek(offset + pool_state_offset)
                assert image.read(1) == b'\x01'  # Exported
                image.seek(offset + pool_state_offset)
                image.write(b'\xff')
            if offset == 0:
                damaged = (digest(blank), digest(member))
                assert healthy_scan() == expected_guid
                assert (digest(blank), digest(member)) == damaged

        damaged = (digest(blank), digest(member))
        invalid = 'invalid TideFS label at offset 0: bad pool state 255'
        text = run('pool', 'scan', '--devices', member)
        assert text.returncode == 0 and f'label: {invalid}' in text.stdout, text
        assert 'pool_guid=' not in text.stdout and 'device_guid=' not in text.stdout, text
        scan = run('pool', 'scan', '--json', '--devices', blank, member)
        assert scan.returncode == 0, scan
        rows = {r['device_path']: r for r in json.loads(scan.stdout)['devices']}
        assert rows[str(blank)]['label_status'] == 'no label', rows
        rejected = rows[str(member)]
        assert rejected['label_status'] == invalid and not rejected['label_valid'], rejected
        assert not rejected['has_tidefs_label'], rejected
        assert rejected['pool_guid'] is None and rejected['device_guid'] is None, rejected
        assert (digest(blank), digest(member)) == damaged
        with member.open('r+b') as image:
            for offset in (0, backup_offset):
                image.seek(offset + pool_state_offset)
                image.write(b'\x01')
        assert (digest(blank), digest(member)) == before

        # A recognizable header in an unknown format must not be discarded
        # in favor of a current-format copy or read using V1 feature offsets.
        version_offset = 4
        for offsets in ((0,), (backup_offset,), (0, backup_offset)):
            with member.open('r+b') as image:
                for offset in offsets:
                    image.seek(offset + version_offset)
                    assert image.read(4) == (1).to_bytes(4, 'little')
                    image.seek(offset + version_offset)
                    image.write((127).to_bytes(4, 'little'))
            unknown = (digest(blank), digest(member))
            for output in ((), ('--json',)):
                result = run('pool', 'scan', *output, '--devices', blank, member)
                assert (f'unsupported label version 127 on {member} '
                        f'at label offset {offsets[0]}') in refusal(result, bool(output)), result
            assert (digest(blank), digest(member)) == unknown
            with member.open('r+b') as image:
                for offset in offsets:
                    image.seek(offset + version_offset)
                    image.write((1).to_bytes(4, 'little'))
            assert (digest(blank), digest(member)) == before

        with member.open('r+b') as image:
            image.write(bytes(LABEL_AREA))
        before = (digest(blank), digest(member))
        assert healthy_scan() == expected_guid
        assert (digest(blank), digest(member)) == before
        print('Pool label scan refused non-member paths and distinguished read failures, '
              'unsupported versions, invalid labels, blank media, and a valid backup.')


if __name__ == '__main__':
    main()
