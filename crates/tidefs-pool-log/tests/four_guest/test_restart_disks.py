# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import tempfile
import unittest
from pathlib import Path
from restart_disks import Restart


class RestartTest(unittest.TestCase):
    def test_reopen_never_creates_or_overwrites_an_image(self):
        with tempfile.TemporaryDirectory() as out:
            r = Restart()
            with self.assertRaises(ValueError):
                r.disk(out, 1, True)
            p = r.disk(out, 1, False)
            with p.open('rb') as f:
                self.assertEqual(f.read(19), b'TideFS/new-disk/1/1')
            self.assertEqual(p, r.disk(out, 1, True))
            p.rename(Path(out) / 'original')
            with self.assertRaises(FileNotFoundError):
                r.disk(out, 1, True)
            with self.assertRaises(ValueError):
                r.disk(out, 1, False)
            p.write_bytes(b'wrong image')
            with self.assertRaises(RuntimeError):
                r.disk(out, 1, True)
            self.assertEqual(p.read_bytes(), b'wrong image')

    def test_stop_all_before_one_before_rest(self):
        for leader in (1, 2, 3):
            r, off, on = Restart(), [], []
            with self.assertRaises(ValueError):
                r.change('ONE', leader, off.append, on.append)
            r.change('OFF', leader, off.append, on.append)
            self.assertEqual((off, on), ([1, 2, 3], []))
            r.change('ONE', leader, off.append, on.append)
            self.assertEqual(on, [leader])
            r.change('REST', leader, off.append, on.append)
            self.assertEqual(sorted(on), [1, 2, 3])
