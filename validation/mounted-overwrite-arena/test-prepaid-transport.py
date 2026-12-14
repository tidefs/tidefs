#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the probe's descriptor and process join without Linux seals."""

import os
import pathlib
import runpy
import signal
import socket
import tempfile
import unittest

probe = runpy.run_path(str(pathlib.Path(__file__).with_name('prepaid-transport.py')))
GRAIN, WIDTH = (probe[name] for name in ('GRAIN', 'WIDTH'))


class MappedPeerTest(unittest.TestCase):
    def test_socket_eof_does_not_unmap_the_shared_file(self):
        with tempfile.TemporaryFile() as backing, tempfile.TemporaryFile() as replacement:
            self.assertEqual(os.pwrite(backing.fileno(), b'A' * WIDTH, 0), WIDTH)
            self.assertEqual(os.pwrite(replacement.fileno(), b'N' * WIDTH, 0), WIDTH)
            with probe['mapped_peer'](backing.fileno(), socket.SOCK_STREAM) as (child, control):
                # The same parent helper has already observed EOF on the
                # offer socket; the child needs no offer channel to write.
                self.assertIsNone(child.poll())
                control.sendall(b'W')
                probe['expect_byte'](control, b'W')
                self.assertEqual(os.pread(backing.fileno(), WIDTH, 0), b'A' * GRAIN + b'X' * GRAIN)
                self.assertEqual(os.pread(replacement.fileno(), WIDTH, 0), b'N' * WIDTH)
                child.kill()
                self.assertEqual(child.wait(timeout=probe['TIMEOUT']), -signal.SIGKILL)


if __name__ == '__main__':
    unittest.main()
