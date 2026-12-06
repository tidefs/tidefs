# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import unittest
from rxe_link import RxeLink


class RxeLinkTest(unittest.TestCase):
    def test_only_direct_udp_to_the_peer_port_counts(self):
        link = RxeLink()
        v6 = bytearray(62)
        v6[12:14], v6[20], v6[56:58] = b'\x86\xdd', 17, (4791).to_bytes(2, 'big')
        link.observe(0, 4, 5, v6)
        with self.assertRaises(RuntimeError):
            link.observe(0, 4, 2, v6)
        v6[20] = 6
        link.observe(0, 4, 5, v6)
        v4 = bytearray(42)
        v4[12:14], v4[14], v4[23], v4[36:38] = b'\x08\x00', 0x45, 17, (4791).to_bytes(2, 'big')
        link.observe(1, 5, 4, v4)
        v4[21] = 1  # a non-initial fragment has no UDP header
        link.observe(1, 5, 4, v4)
        v4[21], v4[37] = 0, 0
        link.observe(1, 5, 4, v4)
        self.assertEqual(dict(link.packets), {(0, 4, 5): 1, (1, 5, 4): 1})
