# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check scheduler attribution at trace and syscall boundaries."""

import unittest
from warm_read_delivery import attribute, slow_read_stages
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


class DeliveryTest(unittest.TestCase):
    def test_tail_ranks_whole_reads_once_and_keeps_each_read_together(self):
        rows = [(24, dict(queue=10, daemon=14))] * 19
        rows += [(30, dict(queue=20, daemon=10)), (32, dict(queue=16, daemon=16))]
        self.assertEqual(slow_read_stages(rows), dict(
            reads=2, application_sum_ns=62, stage_sum_ns=dict(queue=36, daemon=26),
            largest_stage=dict(queue=1, tie=1)))

    def test_select_foreground_overlap_with_other_reply_in_trace(self):
        trace = (
            '# entries-in-buffer/entries-written: 11/11\n'
            'reader-10 [001] .... 1.000020: fuse_request_send: connection 25 req 1 opcode 15 (FUSE_READ) len 80\n'
            'daemon-11 [002] .... 1.000030: sys_exit_read: 0x50\n'
            'daemon-11 [002] .... 1.000032: sys_enter_writev: fd: 0x3\n'
            'daemon-11 [002] .... 1.000035: fuse_request_end: connection 25 req 2 len 131088 error 0\n'
            'daemon-11 [002] .... 1.000036: sys_exit_read: 0x50\n'
            'daemon-11 [002] .... 1.000040: sys_enter_writev: fd: 0x3\n'
            'daemon-11 [002] .... 1.000050: fuse_request_end: connection 25 req 1 len 131088 error 0\n'
            'reader-10 [001] .... 1.000070: fuse_request_send: connection 25 req 3 opcode 15 (FUSE_READ) len 80\n'
            'daemon-12 [003] .... 1.000090: sys_exit_read: 0x50\n'
            'daemon-12 [003] .... 1.000120: sys_enter_writev: fd: 0x3\n'
            'daemon-12 [003] .... 1.000140: fuse_request_end: connection 25 req 3 len 131088 error 0\n'
        )
        calls = [(1_000_010_000, 1_000_060_000), (1_000_060_000, 1_000_160_000)]
        row = attribute(trace, calls, 10, {3}, False, subset={calls[1]})
        short_trace = trace.replace('len 131088 error 0', 'len 4112 error 0')
        self.assertEqual(attribute(short_trace, calls, 10, {3}, False, subset={calls[1]}, width=4096), row)
        with self.assertRaises(AssertionError):
            attribute(short_trace, calls, 10, {3}, False, width=131072)
        self.assertEqual(row['requests'], 2)
        self.assertEqual(row['stages']['send_to_daemon']['sum_ns'], 36_000)
        self.assertEqual(row['overlap_stages']['send_to_daemon']['sum_ns'], 20_000)
        self.assertEqual(row['overlap_stages']['daemon_receive_to_reply']['sum_ns'], 30_000)
        with self.assertRaises(AssertionError):
            attribute(trace, calls, 10, {3}, False, subset={(0, 1)})


    def test_partition_foreground_wait_around_cold_dispatch(self):
        trace = (
            '# entries-in-buffer/entries-written: 14/14\n'
            'kernel-0 [002] .... 1.000010: sched_switch: prev_comm=idle prev_pid=0 prev_prio=120 prev_state=R ==> next_comm=daemon next_pid=11 next_prio=120\n'
            'scanner-12 [003] .... 1.000012: fuse_request_send: connection 25 req 1 opcode 15 (FUSE_READ) len 80\n'
            'daemon-11 [002] .... 1.000020: sys_exit_read: 0x50\n'
            'reader-10 [001] .... 1.000030: fuse_request_send: connection 25 req 2 opcode 15 (FUSE_READ) len 80\n'
            'daemon-11 [002] .... 1.000040: sched_switch: prev_comm=daemon prev_pid=11 prev_prio=120 prev_state=D ==> next_comm=idle next_pid=0 next_prio=120\n'
            'kernel-0 [002] .... 1.000050: sched_wakeup: comm=daemon pid=11 prio=120 target_cpu=002\n'
            'kernel-0 [002] .... 1.000060: sched_switch: prev_comm=idle prev_pid=0 prev_prio=120 prev_state=R ==> next_comm=daemon next_pid=11 next_prio=120\n'
            'daemon-11 [002] .... 1.000070: sys_enter_writev: fd: 0x3\n'
            'daemon-11 [002] .... 1.000080: fuse_request_end: connection 25 req 1 len 131088 error 0\n'
            'daemon-11 [002] .... 1.000090: sys_exit_read: 0x50\n'
            'daemon-11 [002] .... 1.000100: sys_enter_writev: fd: 0x3\n'
            'daemon-11 [002] .... 1.000110: fuse_request_end: connection 25 req 2 len 131088 error 0\n'
            'daemon-11 [002] .... 1.000120: sched_switch: prev_comm=daemon prev_pid=11 prev_prio=120 prev_state=S ==> next_comm=idle next_pid=0 next_prio=120\n'
            'kernel-0 [002] .... 1.000130: sched_wakeup: comm=daemon pid=11 prio=120 target_cpu=002\n'
        )
        warm = [(1_000_025_000, 1_000_115_000)]
        cold = [(1_000_011_000, 1_000_085_000)]
        joined = attribute(trace, warm, 10, {3}, False, subset=set(warm), competitor=(12, cold))
        self.assertEqual(joined['overlap_stages']['send_to_daemon']['sum_ns'], 60_000)
        self.assertEqual(joined['receive_wait'], dict(samples=1, cold_dispatch_overlap=1, states={
            'cold_dispatch': dict(running=30_000, runnable=10_000, blocked=10_000, unknown=0),
            'outside_cold_dispatch': dict(running=10_000, runnable=0, blocked=0, unknown=0),
        }))
        with self.assertRaises(AssertionError):
            attribute(trace.replace('reader-10', 'reader-13'), warm, 10, {3}, False,
                      subset=set(warm), competitor=(12, cold))


if __name__ == '__main__':
    unittest.main()
