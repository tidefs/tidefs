#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the builder with small stand-ins; the mounted test uses real ARM64 inputs."""
import gzip
import os
import subprocess as sp
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


def unpack(image):
    raw = gzip.decompress(image)
    pos = 0
    rows = {}
    while True:
        if raw[pos:pos + 6] != b'070701':
            raise ValueError('bad magic or alignment')
        h = tuple(int(raw[pos+i:pos+i+8], 16) for i in range(6, 110, 8))
        pos += 110
        name = raw[pos:pos+h[11]]
        if not name.endswith(b'\0'):
            raise ValueError('unterminated name')
        name = name[:-1].decode('ascii')
        pos += h[11]
        if any(raw[pos:pos+(-pos % 4)]):
            raise ValueError('nonzero name padding')
        pos = (pos+3) & ~3
        data = raw[pos:pos+h[6]]
        pos += h[6]
        if len(data) != h[6] or any(raw[pos:pos+(-pos % 4)]):
            raise ValueError('bad body or padding')
        pos = (pos+3) & ~3
        if name in rows:
            raise ValueError('duplicate record')
        rows[name] = (h, data)
        if name == 'TRAILER!!!':
            if pos != len(raw):
                raise ValueError('unexpected bytes after trailer')
            return rows


class ArchiveTest(unittest.TestCase):
    def test_build_inputs_and_metadata(self):
        with tempfile.TemporaryDirectory() as work:
            w = Path(work)
            bb = w / 'busybox'; bb.write_bytes(b'BB\0')
            mods = [w / 'first', w / 'second']
            for i, mod in enumerate(mods):
                mod.write_bytes(bytes(range(4+i)))
            cc = w / 'cc'; cc.write_text('#!/bin/sh\nwhile [ "$1" != -o ]; do shift; done\nprintf helper >"$2"\n'); cc.chmod(0o755)

            def build(tag, mask, modules):
                tmp = w / tag; tmp.mkdir()
                return sp.check_output(['sh', '-c', 'umask "$1"; shift; exec "$@"', 'build', mask,
                                        str(HERE / 'mkinitrd.sh'), str(bb), *modules],
                                       env=dict(os.environ, GUEST_CC=str(cc), TMPDIR=str(tmp)))

            image = build('a', '022', mods)
            bb.chmod(0o600); os.utime(bb, (12345, 12345))
            self.assertEqual(image, build('b', '077', mods))
            self.assertEqual(image[:8], b'\x1f\x8b\x08\x00\x00\x00\x00\x00')
            rows = unpack(image)
            self.assertEqual(list(rows)[-3:], ['mod/1.ko', 'mod/2.ko', 'TRAILER!!!'])
            for i, (name, (h, _)) in enumerate(rows.items(), 1):
                self.assertEqual((h[0], h[2], h[3], h[5], *h[7:11], h[12]), (i, 0, 0, 0, 0, 0, 0, 0, 0))
            self.assertEqual(rows['init'][1], (HERE/'init').read_bytes())
            for name in ['init', 'bin/busybox', 'bin/check-access']:
                self.assertEqual(rows[name][0][1], 0o100755)
            self.assertEqual(rows['bin/sh'][0][1], 0o120777)
            self.assertEqual(rows['bin/sh'][1], b'busybox')
            self.assertEqual(rows['bin/busybox'][1], b'BB\0')
            self.assertEqual(rows['mod/1.ko'][0][1], 0o100644)
            self.assertEqual(rows['load-virtio'][1], b'/bin/busybox insmod /mod/1.ko\n/bin/busybox insmod /mod/2.ko\n')
            reverse = build('reverse', '022', mods[::-1])
            self.assertNotEqual(image, reverse)
            self.assertEqual(unpack(reverse)['mod/1.ko'][1], mods[1].read_bytes())
            self.assertEqual(rows['mod/1.ko'][1], mods[0].read_bytes())
            bb.write_bytes(b'BB!')
            changed = build('changed', '022', mods)
            self.assertNotEqual(image, changed)
            self.assertEqual(unpack(changed)['bin/busybox'][1], b'BB!')
            empty = unpack(build('empty', '022', []))
            self.assertEqual(empty['load-virtio'][1], b'')
            self.assertNotIn('mod/1.ko', empty)


if __name__ == '__main__':
    unittest.main()
