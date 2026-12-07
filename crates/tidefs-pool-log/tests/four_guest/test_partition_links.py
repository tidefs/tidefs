# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import unittest
from itertools import permutations
from partition_links import Partition


class PrivateLinkTest(unittest.TestCase):
    def test_rotate_restores_every_path_except_the_new_cut(self):
        for old, new in permutations((1, 2, 3), 2):
            switch = Partition()
            for action, slot, isolated in [('CUT', old, old), ('ROTATE', new, new),
                                          ('HEAL', new, None)]:
                switch.change(action, slot)
                for src, dst in permutations((1, 2, 3, 4), 2):
                    self.assertEqual(switch.drop(src, dst),
                                     isolated in (src, dst) and 4 not in (src, dst))

    def test_bad_controls_do_not_change_topology(self):
        switch = Partition()
        for action, slot in [('HEAL', 1), ('ROTATE', 2), ('CUT', 4)]:
            with self.assertRaises(ValueError):
                switch.change(action, slot)
        self.assertEqual((switch.phase, switch.isolated), (0, None))
        switch.change('CUT', 3)
        with self.assertRaises(ValueError):
            switch.change('ROTATE', 3)
        switch.change('ROTATE', 1)
        with self.assertRaises(ValueError):
            switch.change('HEAL', 3)
        self.assertEqual((switch.phase, switch.isolated), (2, 1))
