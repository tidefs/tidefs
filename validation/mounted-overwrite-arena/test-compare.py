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


class MatchedComparisonTest(unittest.TestCase):
    def run_group(self, failures=()):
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
            self.assertTrue(root.is_dir())
            calls.append((workload, round_no, kind))
            if (workload, round_no, kind) in failures:
                return None
            fields = ('mib_s', 'p95_ms', 'pwrite_p95_ms', 'fsync_p95_ms', 'close_p95_ms',
                      'reopen_read_ms', 'sectors', 'write_ios', 'flushes', 'publications', 'grouped_pairs')
            return dict.fromkeys(fields, round_no) | {'client_p95_ms': [round_no, 2 * round_no]}

        with tempfile.TemporaryDirectory() as temp:
            scratch = pathlib.Path(temp).resolve()
            work = scratch / 'runs'
            work.mkdir()
            args = ['compare.py', '--compare-compact', 'group-matched', '--compact-grid', '64',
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
        self.assertEqual((header['compact_mode'], header['grids']), ('group-matched', [64]))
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


if __name__ == '__main__':
    unittest.main()
