#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Replace one admitted V3 data frame with valid V2 framing during a FUSE mount."""

import argparse
import hashlib
import os
from pathlib import Path
import struct
import subprocess as sp
import tempfile
import time


MARKER = b'tidefs-raw-format-binding-target:'
DATA = MARKER + hashlib.shake_256(MARKER).digest((128 << 10) - len(MARKER))
GUARD_MARKER = b'independent committed format-binding guard:'
GUARD = GUARD_MARKER + hashlib.shake_256(GUARD_MARKER).digest(4096 - len(GUARD_MARKER))
HEADER_LEN = 96
FOOTER_LEN = 16
FNV_OFFSET_BASIS = 0xcbf29ce484222325
FNV_PRIME = 0x00000100000001b3
HEADER_CHECKSUM_SEED = 0x5649424546534831
FOOTER_CHECKSUM_SEED = 0x5649424546534632
KEY_DERIVE_SEED = 0x5649424546534b31
COMMIT_MARKER_BASE = 0xc0a1f00dd15ca11d
MASK64 = (1 << 64) - 1


def rotl(value, bits):
    return ((value << bits) | (value >> (64 - bits))) & MASK64


def checksum64_with_seed(data, seed):
    state = FNV_OFFSET_BASIS ^ seed
    for byte in data:
        state ^= byte
        state = (state * FNV_PRIME) & MASK64
        state ^= rotl(state, 23)
    return state


def commit_marker(kind, sequence, payload_len, payload_checksum, key):
    return (COMMIT_MARKER_BASE
            ^ rotl(kind, 3)
            ^ rotl(sequence, 11)
            ^ rotl(payload_len, 29)
            ^ rotl(payload_checksum, 41)
            ^ rotl(checksum64_with_seed(key, KEY_DERIVE_SEED), 7)) & MASK64


def footer_marker(version, kind, sequence, payload_len, payload_checksum, key):
    return (checksum64_with_seed(key, FOOTER_CHECKSUM_SEED)
            ^ rotl(version, 5)
            ^ rotl(kind, 13)
            ^ rotl(sequence, 17)
            ^ rotl(payload_len, 31)
            ^ rotl(payload_checksum, 47)) & MASK64


def v2_framing(loop):
    with open(loop, 'rb', buffering=0) as member:
        raw = member.read()
    at = raw.find(MARKER)
    assert at >= HEADER_LEN + 44 and raw.find(MARKER, at + len(MARKER)) == -1, \
        'target frame is absent or ambiguous'
    header_at = at - HEADER_LEN - 44  # uncompressed VFSCHNK1 prefix before file bytes
    original_header = raw[header_at:header_at + HEADER_LEN]
    assert original_header[:8] == b'VLOSREC1'
    assert struct.unpack_from('<H', original_header, 8)[0] == 3
    assert struct.unpack_from('<H', original_header, 10)[0] == 1
    assert original_header[14:16] == bytes(2), 'target is not an ordinary plain PUT'
    assert raw[header_at + HEADER_LEN:header_at + HEADER_LEN + 8] == b'VFSCHNK1'
    payload_len = struct.unpack_from('<Q', original_header, 24)[0]
    assert payload_len == len(DATA) + 44 and raw[at:at + len(DATA)] == DATA
    footer_at = header_at + HEADER_LEN + payload_len
    original_footer = raw[footer_at:footer_at + FOOTER_LEN]
    assert original_footer[:8] == b'VLOSEND2'

    kind = struct.unpack_from('<H', original_header, 10)[0]
    sequence = struct.unpack_from('<Q', original_header, 16)[0]
    payload_checksum = struct.unpack_from('<Q', original_header, 32)[0]
    key = original_header[56:88]
    header = bytearray(original_header)
    struct.pack_into('<H', header, 8, 2)
    header[15] = 0
    struct.pack_into('<Q', header, 40, 0)
    struct.pack_into('<Q', header, 48,
                     commit_marker(kind, sequence, payload_len, payload_checksum, key))
    struct.pack_into('<Q', header, 88, 0)
    struct.pack_into('<Q', header, 40, checksum64_with_seed(header, HEADER_CHECKSUM_SEED))
    footer = b'VLOSEND2' + struct.pack(
        '<Q', footer_marker(2, kind, sequence, payload_len, payload_checksum, key))
    return header_at, original_header, bytes(header), footer_at, original_footer, footer


def replace_framing(loop, pieces, replacement):
    header_at, old_header, new_header, footer_at, old_footer, new_footer = pieces
    wanted_header, wanted_footer = ((new_header, new_footer) if replacement
                                    else (old_header, old_footer))
    before_header, before_footer = ((old_header, old_footer) if replacement
                                    else (new_header, new_footer))
    fd = os.open(loop, os.O_RDWR | os.O_SYNC)
    try:
        assert os.pread(fd, HEADER_LEN, header_at) == before_header
        assert os.pread(fd, FOOTER_LEN, footer_at) == before_footer
        assert os.pwrite(fd, wanted_header, header_at) == HEADER_LEN
        assert os.pwrite(fd, wanted_footer, footer_at) == FOOTER_LEN
        os.fsync(fd)
        assert os.pread(fd, HEADER_LEN, header_at) == wanted_header
        assert os.pread(fd, FOOTER_LEN, footer_at) == wanted_footer
    finally:
        os.close(fd)


def sync(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def direct_read(path):
    result = sp.run(['dd', f'if={path}', 'bs=4096', 'iflag=direct', 'status=none'],
                    stdout=sp.PIPE, stderr=sp.PIPE, timeout=30)
    return result.returncode, result.stdout, result.stderr.decode(errors='replace')


def test(cli, scratch, profile, expected):
    case = Path(tempfile.mkdtemp(prefix=f'raw-format-{profile}-', dir=scratch))
    mount = case / 'mnt'
    mount.mkdir()
    image = case / 'member.img'
    with image.open('xb') as member:
        member.truncate(64 << 20)
    env = dict(os.environ, LC_ALL='C', TIDEFS_ROOT_AUTHENTICATION_KEY_HEX='37' * 32)
    pool = 'fmt' + os.urandom(5).hex()
    owner = loop = pieces = None

    def member_hash():
        with open(loop, 'rb', buffering=0) as member:
            return hashlib.file_digest(member, 'sha256').hexdigest()

    def ctl(*args):
        sp.run([cli, *args], env=env, check=True, timeout=30)

    def mounted():
        return sp.run(['mountpoint', '-q', mount], timeout=5).returncode == 0

    def start(phase):
        nonlocal owner
        with (case / f'{phase}.log').open('xb') as log:
            owner = sp.Popen([cli, 'pool', 'import', pool, '--foreground', '--mountpoint', mount,
                              '--coherency', profile, '--devices', loop], env=env,
                             stdin=sp.DEVNULL, stdout=log, stderr=sp.STDOUT)
        until = time.monotonic() + 15
        while time.monotonic() < until and owner.poll() is None and not mounted():
            time.sleep(.05)
        assert owner.poll() is None and mounted(), (case / f'{phase}.log').read_text()

    def export():
        nonlocal owner
        ctl('pool', 'export', pool)
        assert owner.wait(timeout=15) == 0 and not mounted()
        owner = None

    print('fixture:', case, flush=True)
    target, guard = mount / 'target', mount / 'guard'
    try:
        loop = sp.check_output(['losetup', '--find', '--show', image], text=True,
                               timeout=10).strip()
        sp.run(['udevadm', 'settle'], check=True, timeout=20)
        ctl('pool', 'create', pool, '--no-mount', '--zero', '--devices', loop)
        start('seed')
        guard.write_bytes(GUARD)
        target.write_bytes(DATA)
        for path in (guard, target, mount):
            sync(path)
        export()

        # Admit the selected index on a fresh owner without first reading the
        # target body through this process's filesystem engine.
        start('admitted')
        original = member_hash()
        pieces = v2_framing(loop)
        replace_framing(loop, pieces, True)
        code, data, error = direct_read(target)
        if code == 0:
            assert data == DATA
            observed = 'accepted'
        else:
            assert not data and ('Input/output error' in error or 'EIO' in error), error
            observed = 'refused'
        assert direct_read(guard)[:2] == (0, GUARD), 'guard changed during target refusal'
        replace_framing(loop, pieces, False)
        pieces = None
        assert member_hash() == original, 'exact framing restoration changed the member'
        assert direct_read(target)[:2] == (0, DATA), 'restored target differs'
        assert direct_read(guard)[:2] == (0, GUARD), 'restored guard differs'
        assert observed == expected, (observed, expected)
        print('RAW-FORMAT-BINDING-PASS', profile, observed, flush=True)
    finally:
        if pieces is not None and loop is not None:
            try:
                replace_framing(loop, pieces, False)
            except Exception as error:
                print('restore failed:', error, flush=True)
        if owner is not None:
            if owner.poll() is None:
                owner.kill()
                owner.wait(timeout=10)
            if mounted():
                sp.run(['fusermount3', '-uz', mount], check=True, timeout=10)
        if loop is not None:
            sp.run(['losetup', '-d', loop], check=True, timeout=10)
        image.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('profile', choices=('strict', 'writeback'))
    parser.add_argument('--expect', choices=('accepted', 'refused'), default='refused')
    args = parser.parse_args()
    test(args.tidefsctl.resolve(strict=True), args.scratch.resolve(strict=True),
         args.profile, args.expect)


if __name__ == '__main__':
    main()
