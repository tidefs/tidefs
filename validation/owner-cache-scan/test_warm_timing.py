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

    def test_lost_trace_is_rejected(self):
        with self.assertRaisesRegex(AssertionError, 'trace data lost'):
            fuse_intervals('entries-in-buffer/entries-written: 2/3', [], [])


if __name__ == '__main__':
    unittest.main()
