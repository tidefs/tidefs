# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import unittest
from rxe_link import RxeLink


class RxeLinkTest(unittest.TestCase):
    def test_only_direct_udp_to_the_peer_port_counts(self):
        link = RxeLink()
        v6 = bytearray(62)
        v6[12:14], v6[20], v6[56:58] = b'\x86\xdd', 17, (4791).to_bytes(2, 'big')
        self.assertEqual(link.source_step(1), b'SEND-ALLOWED')
        link.observe(1, 4, 5, v6)
        with self.assertRaises(RuntimeError):
            link.observe(1, 4, 2, v6)
        v6[20] = 6
        link.observe(1, 4, 5, v6)
        v4 = bytearray(42)
        v4[12:14], v4[14], v4[23], v4[36:38] = b'\x08\x00', 0x45, 17, (4791).to_bytes(2, 'big')
        link.observe(1, 5, 4, v4)
        v4[21] = 1  # a non-initial fragment has no UDP header
        link.observe(1, 5, 4, v4)
        v4[21], v4[37] = 0, 0
        link.observe(1, 5, 4, v4)
        self.assertEqual(dict(link.packets), {(1, 4, 5): 1, (1, 5, 4): 1})

    def test_inflight_profile_refuses_payload_before_stop_and_local_close(self):
        link = RxeLink()
        msg = bytearray(62)
        msg[12:14], msg[20], msg[56:58] = b'\x86\xdd', 17, (4791).to_bytes(2, 'big')
        with self.assertRaises(RuntimeError):
            link.source_step(0)
        for phase in (0, 1):
            with self.assertRaises(RuntimeError):
                link.observe(phase, 4, 5, msg)
        self.assertEqual(link.source_step(1), b'SEND-ALLOWED')
        with self.assertRaises(RuntimeError):
            link.source_step(1)
        link.observe(1, 4, 5, msg)
        self.assertEqual(dict(link.packets), {(1, 4, 5): 1})

    def test_recalled_source_must_not_send_even_after_the_schedule_signal(self):
        link = RxeLink(no_send=True)
        self.assertEqual(link.source_step(1), b'RECALL-SOURCE')
        frame = bytearray(62)
        frame[12:14], frame[20], frame[56:58] = b'\x86\xdd', 17, (4791).to_bytes(2, 'big')
        with self.assertRaises(RuntimeError):
            link.observe(1, 4, 5, frame)

    def test_dead_source_must_not_send_payload(self):
        link = RxeLink(loss=True)
        frame = bytearray(62)
        frame[12:14], frame[20], frame[56:58] = b'\x86\xdd', 17, (4791).to_bytes(2, 'big')
        for phase in (0, 1):
            with self.assertRaises(RuntimeError):
                link.observe(phase, 4, 5, frame)
