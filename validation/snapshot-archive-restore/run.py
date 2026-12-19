#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Restore a retained snapshot's file tree through an independent archive."""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import struct
import subprocess as sp
import time


KEY_VAR = 'TIDEFS_ROOT_AUTHENTICATION_KEY_HEX'
SOURCE_KEY = '42' * 32
DEST_KEY = '43' * 32
LATE = 'not-in-snapshot'
PAYLOAD = bytes(range(256)) * 32
SPARSE_END = 8 * 1024 * 1024
ACCESS_ACL = 'system.posix_acl_access'
DEFAULT_ACL = 'system.posix_acl_default'
USER_ATTR = 'user.tidefs-backup-check'
NAMED_UID = 65534
OTHER_UID = 65533
# Linux POSIX ACL xattr v2: owner rw, named reader r, owning group none,
# effective mask r, other none. Mode bits alone show only owner and mask.
NO_ID = 2**32 - 1
READ_ACL = struct.pack('<I', 2) + b''.join(struct.pack('<HHI', *entry) for entry in (
    (1, 6, NO_ID), (2, 4, NAMED_UID), (4, 0, NO_ID), (16, 4, NO_ID), (32, 0, NO_ID),
))
METADATA = {
    'nested': {DEFAULT_ACL: READ_ACL, USER_ATTR: b'dir\x00metadata'},
    'nested/payload': {ACCESS_ACL: READ_ACL, USER_ATTR: b'file\x00metadata'},
}
ARCHIVE_METADATA = ('--acls', '--xattrs', '--xattrs-include=user.*')


def run(*args, env=None, cwd=None, check=True):
    result = sp.run(args, env=env, cwd=cwd, timeout=30, capture_output=True)
    if check and result.returncode:
        raise RuntimeError(f'{args}: exit {result.returncode}\n{result.stderr.decode(errors="replace")}')
    return result


def sha256(path):
    with path.open('rb') as handle:
        return hashlib.file_digest(handle, 'sha256').hexdigest()


def tree(root):
    rows = {}
    links = {}
    for path in sorted(root.rglob('*')):
        name = path.relative_to(root).as_posix()
        st = path.lstat()
        mode = stat.S_IMODE(st.st_mode)
        if stat.S_ISREG(st.st_mode):
            first = links.setdefault((st.st_dev, st.st_ino), name)
            rows[name] = ('file', mode, st.st_size, sha256(path), first)
        elif stat.S_ISDIR(st.st_mode):
            rows[name] = ('directory', mode)
        elif stat.S_ISLNK(st.st_mode):
            rows[name] = ('symlink', os.readlink(path))
        else:
            raise AssertionError(f'unexpected entry: {path}')
    return rows


def syncfs(root):
    run('sync', '-f', root)


def sparse_hole(path):
    with path.open('rb') as handle:
        hole = os.lseek(handle.fileno(), 0, os.SEEK_HOLE)
        data = os.lseek(handle.fileno(), hole, os.SEEK_DATA)
    # Do not require the exact boundaries of either allocator's extents.
    assert hole < SPARSE_END // 4 and data >= 3 * SPARSE_END // 4, (path, hole, data)
    return hole, data


def check_metadata(root, expected):
    for name, attrs in METADATA.items():
        path = root / name
        actual = {attr: os.getxattr(path, attr) for attr in os.listxattr(path) if attr in attrs}
        assert actual == (attrs if expected else {}), (name, actual)


def check_access(root, name, readers):
    # Use a cwd inside the mount so callers need no access to host scratch.
    for uid in (NAMED_UID, OTHER_UID):
        result = run('setpriv', f'--reuid={uid}', f'--regid={uid}', '--clear-groups',
                     'cat', '--', name, cwd=root, check=False)
        if uid in readers:
            assert result.returncode == 0 and result.stdout == PAYLOAD, result
        else:
            assert result.returncode != 0 and b'Permission denied' in result.stderr, result


def exercise(cli, work, plain):
    def ctl(*args, key=SOURCE_KEY, check=True):
        return run(cli, *args, env=dict(os.environ, **{KEY_VAR: key}), check=check)

    @contextmanager
    def mount(args, at, label, key):
        log = work / f'{label}.log'
        with log.open('wb') as out:
            proc = sp.Popen([cli, *args], env=dict(os.environ, **{KEY_VAR: key}),
                            stdout=out, stderr=sp.STDOUT)
        try:
            deadline = time.monotonic() + 15
            while not os.path.ismount(at) and proc.poll() is None and time.monotonic() < deadline:
                time.sleep(.025)
            assert os.path.ismount(at), log.read_text()
            yield
            run('umount', at)
            assert proc.wait(timeout=15) == 0, log.read_text()
        finally:
            if os.path.ismount(at):
                run('umount', at)
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=15)

    def create(name, member, key):
        with member.open('xb') as handle:
            handle.truncate(256 * 1024 * 1024)
        out = ctl('pool', 'create', name, '--no-mount', '--file-devices', '--devices', member,
                  '--json', key=key)
        report = json.loads(out.stdout)
        assert report['state'] == 'EXPORTED', report
        return report['pool_guid']

    def import_at(name, at, member, *flags):
        at.mkdir(exist_ok=True)
        return ('pool', 'import', name, '--foreground', '--exit-on-unmount',
                '--mountpoint', at, *flags, '--devices', member)

    source = 'archive-source'
    source_member = work / 'source.img'
    source_mount = work / 'source'
    source_uuid = create(source, source_member, SOURCE_KEY)
    source_claim = Path('/run/tidefs/import') / source_uuid.replace('-', '')
    saved = f'{source}@saved'
    with mount(import_at(source, source_mount, source_member), source_mount, 'source-write', SOURCE_KEY):
        folder = source_mount / 'nested'
        folder.mkdir()
        (folder / 'payload').write_bytes(PAYLOAD)
        (folder / 'payload').chmod(0o640)
        os.link(folder / 'payload', source_mount / 'same-inode')
        (source_mount / 'relative-link').symlink_to('nested/payload')
        (folder / 'empty').mkdir(mode=0o750)
        (folder / 'zero').touch()
        with (folder / 'sparse').open('wb') as handle:
            handle.write(b'first')
            handle.seek(SPARSE_END)
            handle.write(b'last')
        for name, attrs in METADATA.items():
            for attr, value in attrs.items():
                os.setxattr(source_mount / name, attr, value)
        check_metadata(source_mount, True)
        syncfs(source_mount)
        expected = tree(source_mount)
        assert expected['same-inode'][4] == 'nested/payload', expected
        assert expected['nested/payload'][1] == 0o640 and expected['nested/empty'][1] == 0o750, expected
        sparse_hole(folder / 'sparse')
        ctl('snapshot', 'create', saved)
        for name, attrs in METADATA.items():
            for attr in attrs:
                os.removexattr(source_mount / name, attr)
        check_metadata(source_mount, False)
        (folder / 'payload').write_bytes(b'new live version')
        (source_mount / LATE).write_bytes(b'new live entry')
        syncfs(source_mount)
        assert (source_mount / 'same-inode').read_bytes() == b'new live version'
    source_before = sha256(source_member)

    projection = work / 'projection'
    archive = work / 'backup.tar'
    select = ('snapshot', 'export', saved, projection, '--devices', source_member)
    bad = ctl(*select, key=DEST_KEY, check=False)
    assert (bad.returncode == 1 and b'root authentication' in bad.stderr
            and not projection.exists() and not source_claim.exists()), bad
    with mount(select, projection, 'retained-source', SOURCE_KEY):
        assert source_claim.is_file() and os.statvfs(projection).f_flag & os.ST_RDONLY
        assert tree(projection) == expected, tree(projection)
        check_metadata(projection, True)
        source_hole = sparse_hole(projection / 'nested/sparse')
        flags = () if plain else ARCHIVE_METADATA
        run('tar', *flags, '--format=pax', '--sparse', '-cf', archive, '-C', projection, '.')
    assert not source_claim.exists(), 'backup did not release its source claim'
    assert sha256(source_member) == source_before, 'backup changed the exported source member'
    checksum = work / 'backup.tar.sha256'
    checksum.write_bytes(run('sha256sum', archive.name, cwd=work).stdout)
    run('sync', '-f', archive)
    bad_backup = work / 'damaged-backup'
    bad_backup.mkdir()
    damaged = bad_backup / archive.name
    shutil.copyfile(archive, damaged)
    shutil.copyfile(checksum, bad_backup / checksum.name)
    with damaged.open('r+b') as handle:
        handle.write(b'not the saved archive')
    bad = run('sha256sum', '-c', checksum.name, cwd=bad_backup, check=False)
    assert bad.returncode != 0 and b'FAILED' in bad.stdout, bad
    run('sha256sum', '-c', checksum.name, cwd=work)

    # Remove only the member we created, once the standalone archive is stored.
    source_member.unlink()
    assert not source_member.exists()
    dest = 'archive-destination'
    dest_member = work / 'destination.img'
    dest_mount = work / 'destination'
    dest_uuid = create(dest, dest_member, DEST_KEY)
    assert source_uuid != dest_uuid
    with mount(import_at(dest, dest_mount, dest_member), dest_mount, 'restore-write', DEST_KEY):
        assert not list(dest_mount.iterdir())
        run('tar', *flags, '--same-permissions', '-xf', archive, '-C', dest_mount)
        syncfs(dest_mount)
    dest_before = sha256(dest_member)
    with mount(import_at(dest, dest_mount, dest_member, '--read-only', '--options', 'allow_other,noatime'),
               dest_mount, 'restore-read', DEST_KEY):
        assert tree(dest_mount) == expected, (tree(dest_mount), expected)
        assert not (dest_mount / LATE).exists()
        assert (dest_mount / 'relative-link').read_bytes() == PAYLOAD
        dest_hole = sparse_hole(dest_mount / 'nested/sparse')
        check_metadata(dest_mount, not plain)
        check_access(dest_mount, 'nested/payload', () if plain else (NAMED_UID,))
    assert sha256(dest_member) == dest_before, 'read-only reopen changed the destination member'
    report = json.loads(ctl('pool', 'integrity-check', dest, '--json', '--devices', dest_member,
                            key=DEST_KEY).stdout)
    assert report['pass'] and report['dataset_path'] == 'root', report
    assert sha256(dest_member) == dest_before, 'integrity check changed the destination member'
    with mount(import_at(dest, dest_mount, dest_member, '--options', 'allow_other,noatime'),
               dest_mount, 'restore-inheritance', DEST_KEY):
        child = dest_mount / 'nested/new-child'
        child.write_bytes(PAYLOAD)
        if plain:
            assert ACCESS_ACL not in os.listxattr(child)
        else:
            assert os.getxattr(child, ACCESS_ACL) == READ_ACL
        # No default ACL means this normally created mode-0644 file is public.
        check_access(dest_mount, 'nested/new-child', (NAMED_UID, OTHER_UID) if plain else (NAMED_UID,))
    print(json.dumps({'source_pool': source_uuid, 'destination_pool': dest_uuid,
                      'archive_metadata_flags': list(flags),
                      'cold_metadata_and_access_checked': True,
                      'child_inheritance_checked': True,
                      'archive_sha256': sha256(archive), 'archive_bytes': archive.stat().st_size,
                      'wrong_source_key_refused': True, 'changed_archive_refused': True,
                      'source_removed_before_restore': True, 'source_sparse_hole': source_hole,
                      'destination_sparse_hole': dest_hole, 'tree': expected,
                      'offline_integrity_pass': report['pass']}, indent=2))


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=lambda path: Path(path).resolve(strict=True))
    parser.add_argument('work', type=lambda path: Path(path).absolute(), help='new scratch directory')
    parser.add_argument('--plain', action='store_true', help='verify the control without ACL and xattr archive flags')
    args = parser.parse_args()
    if not __debug__ or os.geteuid() != 0:
        parser.error('run as root with assertions enabled')
    if not os.path.ismount('/run') or not (Path('/run/tidefs').is_dir() and not any(Path('/run/tidefs').iterdir())):
        parser.error('use the private empty /run described in the README')
    os.environ.pop('TAR_OPTIONS', None)
    os.umask(0o022)
    args.work.mkdir(mode=0o700)
    exercise(args.tidefsctl, args.work, args.plain)
