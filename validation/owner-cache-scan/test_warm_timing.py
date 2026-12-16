# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check scheduler attribution at trace and syscall boundaries."""

import unittest
from warm_timing import Timeline, fuse_intervals


class TimelineTest(unittest.TestCase):
    def test_cut_across_block_wake_and_preempt(self):
        timeline = Timeline([(10, 'block'), (20, 'wake'), (30, 'run'),
                             (50, 'preempt'), (55, 'run')], 'running')
        self.assertEqual(timeline.split(5, 60), dict(running=30, runnable=15,
                                                    blocked=10, unknown=0))
        self.assertEqual(timeline.split(20, 50), dict(running=20, runnable=10,
                                                     blocked=0, unknown=0))

    def test_unknown_initial_state_and_duplicate_wakes(self):
        timeline = Timeline([(10, 'wake'), (10, 'wake'), (15, 'run'), (20, 'wake')], 'unknown')
        self.assertEqual(timeline.split(0, 30), dict(running=15, runnable=5,
                                                    blocked=0, unknown=10))

    def test_switch_without_wake_is_rejected(self):
        with self.assertRaises(AssertionError):
            Timeline([(10, 'block'), (15, 'run')], 'running')

    def test_optional_page_hits_allow_empty_and_sparse_traces(self):
        empty = '# entries-in-buffer/entries-written: 0/0\n'
        self.assertEqual(fuse_intervals(empty, [(1, 1000)], allow_page_hits=True), [None])
        with self.assertRaisesRegex(AssertionError, 'missing FUSE READ'):
            fuse_intervals(empty, [(1, 1000)])
        trace = (
            '# entries-in-buffer/entries-written: 2/2\n'
            'reader-10 [001] .... 1.000020: fuse_request_send: connection 25 req 1 opcode 15 (FUSE_READ) len 80\n'
            'daemon-11 [002] .... 1.000030: fuse_request_end: connection 25 req 1 len 131088 error 0\n'
        )
        app = [(10**9, 10**9 + 10_000), (10**9 + 15_000, 10**9 + 50_000)]
        self.assertEqual(fuse_intervals(trace, app, allow_page_hits=True),
                         [None, (10**9 + 20_000, 10**9 + 30_000, 11)])

    def test_lost_trace_is_rejected(self):
        with self.assertRaisesRegex(AssertionError, 'trace data lost'):
            fuse_intervals('entries-in-buffer/entries-written: 2/3', [], [])


if __name__ == '__main__':
    unittest.main()
