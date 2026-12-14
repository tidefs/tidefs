#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Local tests of the compact-write runner, without FUSE or Pool media."""

import os
import pathlib
import runpy
import subprocess as sp
import sys
import tempfile
import unittest
from unittest.mock import patch

fixture = runpy.run_path(str(pathlib.Path(__file__).with_name('compact-write.py')))
Case = fixture['Case']


class RefusalTest(unittest.TestCase):
    def probe(self, diagnostic, expected):
        # Invoke a fresh child to check the actual log offset and exit handling.
        # The older diagnostic must not satisfy the exact refusal assertion.
        with tempfile.TemporaryFile() as log:
            log.write(expected + b'\n')
            log.flush()
            case = Case.__new__(Case)
            case.targets = [pathlib.Path('/unused-target')]
            case.members = [pathlib.Path('/unused-member')]
            case.locks = case.sockets = pathlib.Path('/unused-control')
            case.ids = [('pool', 'member', 'dataset')]
            case.pair = case.group = True
            case.overlap = False
            case.log = log

            def launch(program, *args, key, env):
                self.assertEqual(program, 'tidefs-compact-qa-mount')
                self.assertEqual(args[-1], '--write-overlap')
                self.assertTrue(key)
                self.assertNotIn('LD_PRELOAD', env)
                self.assertNotIn('TIDEFS_ARENA_QA_WRITE_FLAGS', env)
                self.assertNotIn('TIDEFS_COMPACT_OWNER_TRACE', env)
                self.assertEqual(env.get('TIDEFS_COMPACT_QA_CHECKPOINT_GROUP'), '1')
                return sp.Popen([sys.executable, '-c', 'import os,sys; os.write(2, sys.argv[1].encode()); sys.exit(1)',
                                 diagnostic], stderr=log)

            case.launch = launch
            env = {'LD_PRELOAD': 'would-fail', 'TIDEFS_COMPACT_OWNER_TRACE': 'stale'}
            with patch.dict(os.environ, env, clear=True), patch.dict(Case.mount.__globals__, attached=lambda _: False):
                case.mount(0, valid=False, refusal=expected)

    def test_selected_damage_accepts_its_current_refusal(self):
        self.probe('Error: compact handoff: UnverifiedClosure', b'compact handoff: UnverifiedClosure')

    def test_old_refusal_cannot_mask_unrelated_failure(self):
        with self.assertRaisesRegex(AssertionError, 'log already exists'):
            self.probe('injected wire log already exists', b'compact handoff: UnverifiedClosure')


if __name__ == '__main__':
    unittest.main()
