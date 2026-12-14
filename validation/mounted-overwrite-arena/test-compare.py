#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Local tests of census accounting and workload boundaries, without mounts."""

import pathlib
import tempfile
import unittest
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


if __name__ == '__main__':
    unittest.main()
