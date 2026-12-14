#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Test the offer owner and its byte framing using real local pipes."""

from contextlib import contextmanager
import os
import pathlib
import runpy
import select
import subprocess as sp
import sys
import unittest

probe = runpy.run_path(str(pathlib.Path(__file__).with_name('prepaid-pipe.py')))
Input, State = (probe[name] for name in ('Input', 'State'))


@contextmanager
def offer(destination):
    reader, writer = os.pipe()
    read = Input(reader, destination)
    try:
        with os.fdopen(writer, 'wb', buffering=0) as write:
            yield read, write
    finally:
        read.close()


class PrivateInputTest(unittest.TestCase):
    def test_exact_input_is_not_committed_before_eof(self):
        body = bytearray(b'----')
        with offer(body) as (read, write):
            self.assertEqual(read.poll(), State.Pending)
            self.assertEqual(write.write(b'ABCD'), len(body))
            self.assertEqual(read.poll(), State.Pending)
            self.assertEqual(read.poll(), State.Pending)
            write.close()
            self.assertEqual(read.poll(), State.Exact)
            self.assertEqual(body, b'ABCD')

    def test_duplicate_writer_defers_eof_even_after_a_full_body(self):
        with offer(bytearray(4)) as (read, write):
            with os.fdopen(os.dup(write.fileno()), 'wb', buffering=0) as retained:
                self.assertEqual(write.write(b'ABCD'), 4)
                write.close()
                self.assertEqual(read.poll(), State.Pending)
                self.assertEqual(read.poll(), State.Pending)
                self.assertEqual(retained.write(b'X'), 1)
                self.assertEqual(read.poll(), State.Long)

    def test_underfill_and_overflow_do_not_complete(self):
        for data, rejected in ((b'ABC', State.Short), (b'ABCDE', State.Long)):
            with self.subTest(data=data), offer(bytearray(4)) as (read, write):
                self.assertEqual(write.write(data), len(data))
                write.close()
                self.assertEqual(read.poll(), State.Pending)
                self.assertEqual(read.poll(), rejected)

    def test_stalled_tail_does_not_block_an_independent_offer(self):
        with offer(bytearray(4)) as (stalled, old), offer(bytearray(4)) as (peer, live):
            old.write(b'A')
            self.assertEqual(stalled.poll(), State.Pending)
            live.write(b'PEER')
            live.close()
            self.assertEqual(peer.poll(), State.Pending)
            self.assertEqual(peer.poll(), State.Exact)
            self.assertEqual(peer.destination, b'PEER')
            self.assertEqual(stalled.poll(), State.Pending)

    def test_streams_a_two_grain_offer_under_pipe_backpressure(self):
        data = bytes(range(256)) * 1024
        body = bytearray(len(data))
        with offer(body) as (read, write):
            os.set_blocking(write.fileno(), False)
            offset = 0
            while offset < len(data):
                sent = write.write(memoryview(data)[offset:])
                self.assertIsNotNone(sent, 'pipe did not drain between writes')
                self.assertGreater(sent, 0)
                offset += sent
                self.assertEqual(read.poll(), State.Pending)
                self.assertEqual(read.used, offset)
            self.assertEqual(read.poll(), State.Pending)
            write.close()
            self.assertEqual(read.poll(), State.Exact)
            self.assertEqual(body, data)

    def test_abandoned_writer_cannot_change_reused_input_buffer(self):
        body = bytearray(4)
        with offer(body) as (abandoned, write):
            # The child retains just the old pipe writer. Trigger its next
            # write only after closing the read end and opening a fresh use.
            program = '''
import os, sys
fd = int(sys.argv[1])
os.write(fd, b'OLD')
sys.stdout.buffer.write(b'R')
sys.stdout.buffer.flush()
if sys.stdin.buffer.read(1) != b'W':
    sys.exit(2)
try:
    os.write(fd, b'X')
except BrokenPipeError:
    sys.exit(0)
sys.exit(1)
'''
            with sp.Popen([sys.executable, '-c', program, str(write.fileno())],
                          pass_fds=(write.fileno(),), stdin=sp.PIPE, stdout=sp.PIPE) as child:
                try:
                    write.close()
                    ready, _, _ = select.select([child.stdout], [], [], 3)
                    self.assertTrue(ready, 'old writer did not reach the gate')
                    self.assertEqual(os.read(child.stdout.fileno(), 1), b'R')
                    self.assertEqual(abandoned.poll(), State.Pending)
                    self.assertEqual(body, b'OLD\0')
                    abandoned.close()
                    with offer(body) as (new, live):
                        live.write(b'NEW!')
                        live.close()
                        out, _ = child.communicate(b'W', timeout=3)
                        self.assertEqual((child.returncode, out), (0, b''))
                        self.assertEqual(new.poll(), State.Pending)
                        self.assertEqual(new.poll(), State.Exact)
                        self.assertEqual(body, b'NEW!')
                finally:
                    if child.poll() is None:
                        child.kill()
                    child.wait(timeout=3)


if __name__ == '__main__':
    unittest.main()
