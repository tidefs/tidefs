# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import tempfile
import unittest
from holder_restart import HolderRestart


class HolderRestartTest(unittest.TestCase):
    def test_only_selected_reader_cut_and_writer_reopen(self):
        h = HolderRestart(b'DRAINED')
        off, on, replies = [], [], []
        def line(slot, text):
            h.console(slot, text, {1, 2, 3}, off.append, on.append, replies.append)
        for n in range(1, 6):
            h.record_boot(n, str(n))
        line(4, b'S9-ASK-CUT')
        h.start_cut({1, 2}, replies.append)
        self.assertEqual(replies, [])
        with self.assertRaises(RuntimeError):
            line(5, b'S9-READER-CUT DRAINED')
        h.start_cut({1, 2, 3}, replies.append)
        h.start_cut({1, 2, 3}, replies.append)
        for slot, cmd in ((5, b'S9-READER-CUT SAVED'), (5, b'S9-READER-CUT PINNED'),
                          (4, b'S9-READER-CUT DRAINED'),
                          (4, b'S9-REOPEN-READER')):
            with self.assertRaises(RuntimeError):
                line(slot, cmd)
        self.assertEqual((off, on), ([], []))
        line(5, b'S9-READER-CUT DRAINED')
        self.assertEqual((off, on, replies), ([5], [], [b'DRAINED', b'READER-OFF']))
        with self.assertRaises(RuntimeError):
            line(5, b'S9-REOPEN-READER')
        line(4, b'S9-REOPEN-READER')
        for slot, boot in ((5, '5'), (5, '1'), (4, 'new')):
            with self.assertRaises(RuntimeError):
                h.record_boot(slot, boot)
        h.record_boot(5, 'new')
        self.assertEqual(on, [5])
        with self.assertRaises(RuntimeError):
            line(4, b'S9-REOPEN-READER')

    def test_missing_disk_is_not_recreated(self):
        h = HolderRestart(b'SAVED')
        with tempfile.TemporaryDirectory() as out:
            p = h.disk(out, False)
            self.assertEqual(h.disk(out, True), p)
            p.unlink()
            with self.assertRaises(FileNotFoundError):
                h.disk(out, True)
            self.assertFalse(p.exists())
