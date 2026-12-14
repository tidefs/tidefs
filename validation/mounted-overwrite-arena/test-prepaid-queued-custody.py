#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the queue join with private local files and no Pool."""

import pathlib
import runpy
import socket
import unittest

probe = runpy.run_path(str(pathlib.Path(__file__).with_name('prepaid-queued-custody.py')))


class QueuedCustodyTest(unittest.TestCase):
    def test_receive_and_discard_both_hold_takeover_until_the_last_reference(self):
        for mode, length in (('receive', probe['WIDTH']), ('discard', 0)):
            with self.subTest(mode=mode):
                row = probe['probe'](mode, socket.SOCK_STREAM, sealed=False)
                self.assertEqual(row['checked_body_bytes'], length)


    def test_busy_before_release_leaves_the_conflicting_lock(self):
        early = probe['busy_probe'](socket.SOCK_STREAM, sealed=False, early=True)
        self.assertTrue(early['locked_at_reply'])
        after = probe['busy_probe'](socket.SOCK_STREAM, sealed=False, early=False)
        self.assertFalse(after['locked_at_reply'])


if __name__ == '__main__':
    unittest.main()
