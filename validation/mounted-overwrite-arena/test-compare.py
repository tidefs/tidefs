#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Local tests of census accounting and workload boundaries, without mounts."""

import io
import json
import os
import pathlib
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import patch

import compare


class CensusTest(unittest.TestCase):
    def test_selected_census_pays_for_retained_grains(self):
        ids = ('pool', 'member', 'dataset')
        media, path = pathlib.Path('qa-media'), pathlib.Path('image')
        with patch.object(compare, 'command', return_value=b'12 64 3 55 6 3 7 6\n') as command:
            record = compare.compact_use(media, path, ids, 64, 3 * compare.GRAIN)
        command.assert_called_once_with(media, 'census', path, *ids, data=compare.KEY)
        self.assertEqual(record['effective_headroom'], 58 * compare.GRAIN)
        self.assertEqual(record['inode_versions'], [7, 6])

    def test_reject_inconsistent_census(self):
        for row in (b'12 64 3 55 6 2 7 6', b'12 64 3 54 6 3 7 6', b'12 64 3 55 6 3 13 6'):
            with self.subTest(row=row), patch.object(compare, 'command', return_value=row):
                with self.assertRaises(ValueError):
                    compare.compact_use('media', 'image', ('p', 'm', 'd'), 64, 3 * compare.GRAIN)

    def test_group_count_joins_exact_writes_and_selected_generations(self):
        before = dict(generation=11, inode_versions=[6, 6])
        after = dict(generation=17, inode_versions=[10, 10])
        self.assertEqual(compare.compact_activity(before, after, 2, 4, True),
                         dict(publications=6, grouped_pairs=2))
        with self.assertRaises(ValueError):
            compare.compact_activity(before, after, 2, 4, False)
        for gen, versions in ((14, [10, 10]), (20, [10, 10]), (17, [11, 9])):
            with self.subTest(gen=gen, versions=versions), self.assertRaises(ValueError):
                compare.compact_activity(before, dict(generation=gen, inode_versions=versions), 2, 4, True)


class CompactSelectorTest(unittest.TestCase):
    def test_reopen_requires_identical_frames_at_the_same_generation(self):
        frame = bytearray(compare.FRAME)
        frame[:8] = b'TIDERNG1'
        frame[40:48] = (17).to_bytes(8, 'little')
        frame[48:56] = (21).to_bytes(8, 'little')
        with tempfile.TemporaryDirectory() as scratch:
            member = pathlib.Path(scratch) / 'member'
            with member.open('w+b', buffering=0) as f:
                for offset in compare.COPIES:
                    f.seek(offset)
                    f.write(frame)
                original = compare.compact_selector(member, 17)
                self.assertEqual(compare.compact_selector(member, 17, expected=original), original)
                with self.assertRaisesRegex(ValueError, 'census generation 18'):
                    compare.compact_selector(member, 18)

                # The replacement has the same generation but names another slot.
                frame[48:56] = (22).to_bytes(8, 'little')
                f.seek(compare.COPIES[0])
                f.write(frame)
                with self.assertRaisesRegex(ValueError, 'do not agree'):
                    compare.compact_selector(member, 17, expected=original)
                for offset in compare.COPIES[1:]:
                    f.seek(offset)
                    f.write(frame)
                self.assertEqual(compare.compact_selector(member, 17), bytes(frame))
                with self.assertRaisesRegex(ValueError, 'changed the timed selector frame'):
                    compare.compact_selector(member, 17, expected=original)
                f.truncate(compare.COPIES[-1] + compare.FRAME - 1)
                with self.assertRaisesRegex(ValueError, 'do not agree'):
                    compare.compact_selector(member, 17)


class WorkloadTest(unittest.TestCase):
    def test_burst_syncs_each_complete_eight_and_drains_close(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = pathlib.Path(scratch)
            sizes = (2 * compare.GRAIN, compare.GRAIN)
            for name, size in zip(compare.FILES, sizes):
                (root / name).write_bytes(bytes(size))
            with patch.object(compare, 'STEPS', 16), patch.object(compare.os, 'fsync', wraps=compare.os.fsync) as fsync:
                sample, window = compare.timed(root, 2, 'burst-sync', warm=8, sizes=sizes)
                self.assertEqual(fsync.call_count, 6)  # two warmup and four timed
                self.assertEqual(sample['writes'], 32)
                self.assertEqual(sample['fsyncs'], 4)
                self.assertGreater(window[1], window[0])
                for i, size in enumerate(sizes):
                    compare.verify(root / compare.FILES[i], compare.body(i, 15, size))
                with self.assertRaises(ValueError):
                    compare.timed(root, 2, 'burst-sync', warm=7, sizes=sizes)

    def test_existing_sync_censuses_after_warmup_and_before_timing(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = pathlib.Path(scratch)
            size = compare.GRAIN
            (root / 'alpha').write_bytes(bytes(size))

            def check_warmup():
                compare.verify(root / 'alpha', compare.body(0, -1))

            with patch.object(compare, 'STEPS', 8):
                sample, _ = compare.timed(root, 1, warm=8, before_timing=check_warmup)
            self.assertEqual((sample['writes'], sample['fsyncs']), (8, 8))
            compare.verify(root / 'alpha', compare.body(0, 7))


class ZfsDirectBytesTest(unittest.TestCase):
    def test_accept_only_exact_direct_payload_and_report_arc_activity_separately(self):
        def counters(direct, arc):
            return dict(direct_write_bytes=direct, arc_write_bytes=arc)

        start = counters(64, 32)
        self.assertEqual(compare.require_zfs_direct_bytes(start, counters(576, 128), 512),
                         dict(zfs_direct_write_bytes=512, zfs_arc_write_bytes=96))
        for direct, arc in ((64, 544), (575, 33), (577, 32), (63, 32), (576, 31)):
            with self.subTest(direct=direct, arc=arc), self.assertRaisesRegex(ValueError, 'expected 512 direct bytes'):
                compare.require_zfs_direct_bytes(start, counters(direct, arc), 512)

    def test_parse_linux_counters_and_reject_missing_duplicate_or_malformed_rows(self):
        with tempfile.TemporaryDirectory() as scratch:
            stats = pathlib.Path(scratch) / 'iostats'
            header = '70 1 0x01 26 7072 8577844978 661416318663496\nname type data\n'
            rows = 'arc_write_bytes 4 200\ndirect_write_bytes 4 512\n'
            stats.write_text(header + 'direct_write_count 4 2\n' + rows)
            self.assertEqual(compare.zfs_write_bytes(stats), dict(arc_write_bytes=200, direct_write_bytes=512))
            invalid = (rows.splitlines()[0], rows + 'arc_write_bytes 4 200\n', rows.replace('512', '-1'),
                       rows.replace('512', '512 extra'), rows.replace('bytes 4', 'bytes 1'))
            for sample in invalid:
                with self.subTest(sample=sample), self.assertRaises(ValueError):
                    stats.write_text(header + sample)
                    compare.zfs_write_bytes(stats)


    def test_group_direct_arm_rejects_buffered_sample_before_export(self):
        calls = []
        def command(*args, **kwargs):
            if args[:2] == ('zpool', 'create'):
                self.assertIn('sync=standard', args)
            elif args[:2] == ('zfs', 'get'):
                return (b'atime\toff\nchecksum\tblake3\ncompression\toff\ndedup\toff\n'
                        b'recordsize\t131072\nsync\tstandard\n')
            elif args[0] == 'findmnt':
                return b'zfs\n'
            elif args[:2] == ('zpool', 'sync'):
                calls.append('sync')
            elif args[:2] not in (('zfs', 'snapshot'), ('zpool', 'list')):
                self.fail(f'unexpected command: {args}')
            return b''

        def timed(target, clients, workload, *, before_timing, sizes, direct, **kwargs):
            self.assertTrue(direct)
            self.assertEqual(sizes, (2 * compare.GRAIN, compare.GRAIN))
            calls.append('warmup')
            before_timing()
            calls.append('timed writes')
            return {}, (1, 2)

        def counter_bytes(path):
            self.assertEqual(path.parent.parent, pathlib.Path('/proc/spl/kstat/zfs'))
            self.assertTrue(path.parent.name.startswith('tfovr'))
            self.assertEqual(path.name, 'iostats')
            calls.append('counters')
            return dict(direct_write_bytes=0, arc_write_bytes=calls.count('counters') * compare.GRAIN)

        with tempfile.TemporaryDirectory() as scratch:
            root = pathlib.Path(scratch)
            disk = root / 'stat'
            disk.write_text('0 ' * 17)
            def allocate(fd, offset, length):
                os.ftruncate(fd, length)
                os.pwrite(fd, bytes(length), offset)

            output = io.StringIO()
            with patch.object(compare.os, 'posix_fallocate', allocate, create=True), \
                    patch.object(compare, 'command', command), patch.object(compare, 'zfs_use', return_value={}), \
                    patch.object(compare, 'mounted', return_value=False), patch.object(compare, 'timed', timed), \
                    patch.object(compare, 'zfs_write_bytes', counter_bytes), redirect_stdout(output):
                self.assertIsNone(compare.run_arm(root, root, None, 'zfs', 2, 1, disk, grains=64, capacity=True,
                                                  wide=True, compact_compare=True, group_direct=True))
        self.assertEqual(calls, ['warmup', 'sync', 'counters', 'timed writes', 'counters'])
        row = json.loads(output.getvalue())
        self.assertEqual((row['result'], row['direct_requested']), ('failed', True))
        self.assertIn('OpenZFS counted 0 direct', row['error'])


class MatchedComparisonTest(unittest.TestCase):
    def run_group(self, failures=(), *, mode="group-matched"):
        output = io.StringIO()
        calls = []
        counters = pathlib.Path('/sys/dev/block/7:1/stat')
        exists, readlink = pathlib.Path.exists, os.readlink

        def command(*args):
            if args[:2] == ('findmnt', '-rn'):
                return {'MAJ:MIN': b'7:1\n', 'FSTYPE': b'ext4\n'}[args[-1]]
            if args[:2] == ('zfs', 'version'):
                return b'test OpenZFS version\n'
            if args[0] == 'sha256sum':
                return b'test digest\n'
            self.fail(f'unexpected command: {args}')

        def namespace(path, *args, **kwargs):
            if path in ('/proc/self/ns/mnt', '/proc/1/ns/mnt'):
                return path
            return readlink(path, *args, **kwargs)

        def run_arm(root, bins, stock, kind, clients, round_no, disk, *, workload, **kwargs):
            self.assertEqual((clients, disk, kwargs['grains']), (2, counters, 64))
            self.assertEqual(kwargs['group_direct'], mode == 'group-direct')
            self.assertTrue(root.is_dir())
            calls.append((workload, round_no, kind))
            if (workload, round_no, kind) in failures:
                return None
            fields = ('mib_s', 'p95_ms', 'pwrite_p95_ms', 'fsync_p95_ms', 'close_p95_ms',
                      'reopen_read_ms', 'sectors', 'write_ios', 'flushes', 'publications', 'grouped_pairs')
            sample = dict.fromkeys(fields, round_no) | {'client_p95_ms': [round_no, 2 * round_no]}
            if mode == 'group-direct' and kind == 'zfs':
                sample.update(zfs_direct_write_bytes=compare.STEPS * 3 * compare.GRAIN, zfs_arc_write_bytes=round_no)
            return sample

        with tempfile.TemporaryDirectory() as temp:
            scratch = pathlib.Path(temp).resolve()
            work = scratch / 'runs'
            work.mkdir()
            args = ['compare.py', '--compare-compact', mode, '--compact-grid', '64',
                    '--scratch', str(scratch), '--compact-scratch', str(work), '--bin-dir', str(work),
                    '--stock', str(work / 'unused'), '--disposable-host', os.uname().nodename]
            with patch.object(sys, 'argv', args), patch.object(compare.os, 'geteuid', return_value=0), \
                    patch.object(compare.os, 'readlink', side_effect=namespace), \
                    patch.object(compare.os, 'sched_getaffinity', return_value={0}, create=True), \
                    patch.object(pathlib.Path, 'exists', lambda path: path == counters or exists(path)), \
                    patch.object(compare, 'mounted', return_value=True), patch.object(compare, 'command', command), \
                    patch.object(compare, 'run_arm', run_arm), redirect_stdout(output):
                if failures:
                    with self.assertRaises(SystemExit) as error:
                        compare.main()
                    self.assertEqual(error.exception.code, 1)
                else:
                    compare.main()
            self.assertEqual(list(work.iterdir()), [])

        arms = ('compact-overlap', 'compact-group', 'zfs')
        self.assertEqual(calls, [(workload, index + 1, arm) for workload in ('sync', 'burst-sync')
                                 for index in range(3) for arm in arms[index:] + arms[:index]])
        header, *rows = [json.loads(line) for line in output.getvalue().splitlines()]
        self.assertEqual((header['compact_mode'], header['grids']), (mode, [64]))
        return rows

    def test_group_rejects_an_incomplete_set_without_reporting_partial_medians(self):
        rows = self.run_group((('sync', 2, 'zfs'), ('sync', 1, 'compact-group'), ('sync', 3, 'compact-group')))
        self.assertEqual([row for row in rows if row['workload'] == 'sync'], [
            dict(grid=64, workload='sync', clients=2, result='incomplete',
                 missing_rounds={'compact-group': [1, 3], 'zfs': [2]}),
        ])
        self.assertEqual([row['result'] for row in rows if row['workload'] == 'burst-sync'], ['median'] * 3)

    def test_group_reports_complete_sets_as_separate_workloads(self):
        rows = self.run_group()
        self.assertEqual([(row['workload'], row['arm']) for row in rows],
                         [(mode, arm) for mode in ('sync', 'burst-sync')
                          for arm in ('compact-overlap', 'compact-group', 'zfs')])
        for row in rows:
            self.assertEqual((row['result'], row['mib_s'], row['client_p95_ms']), ('median', 2, [2, 4]))
            self.assertEqual('publications' in row, row['arm'] != 'zfs')


    def test_group_direct_uses_both_workloads_and_reports_zfs_counters(self):
        rows = self.run_group(mode='group-direct')
        self.assertEqual(len(rows), 6)
        for row in rows:
            self.assertEqual('publications' in row, row['arm'] != 'zfs')
            if row['arm'] == 'zfs':
                self.assertEqual(row['zfs_direct_write_bytes'], compare.STEPS * 3 * compare.GRAIN)
                self.assertEqual(row['zfs_arc_write_bytes'], 2)
            else:
                self.assertNotIn('zfs_direct_write_bytes', row)
        rows = self.run_group((('burst-sync', 3, 'zfs'),), mode='group-direct')
        self.assertEqual([row for row in rows if row['workload'] == 'burst-sync'], [
            dict(grid=64, workload='burst-sync', clients=2, result='incomplete', missing_rounds={'zfs': [3]}),
        ])


if __name__ == '__main__':
    unittest.main()
