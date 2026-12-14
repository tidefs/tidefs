#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Local tests of the compact-write runner, without FUSE or Pool media."""

import fcntl
import os
import pathlib
import runpy
import signal
import socket
import subprocess as sp
import sys
import tempfile
import unittest
from unittest.mock import Mock, call, patch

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


class PeerWidthReceiptTest(unittest.TestCase):
    def test_requires_refusal_before_worker_and_exact_peer_completion(self):
        ids = ('01' * 16, '02' * 16, '03' * 16)
        who = (*map(bytes.fromhex, ids[:2]), 42)
        refused = (*who, 1, 2, 1, 3, 2, 20, 0, 0, 0, 21, 2)
        done = (*who, 4, 2, 4, 3, 1, 22, 23, 24, 25, 26, 1)
        check = fixture['check_peer_width_receipts']
        check([refused, done], ids, 42)
        for rows in ([done, refused], [(*refused[:10], 24, *refused[11:]), done],
                     [refused, (*done[:2], 43, *done[3:])],
                     [refused, (*done[:6], 4, *done[7:])]):
            with self.subTest(rows=rows), self.assertRaises(AssertionError):
                check(rows, ids, 42)


    def test_owner_death_joins_old_provider_and_fresh_epoch_separately(self):
        ids = ('01' * 16, '02' * 16, '03' * 16)
        addresses = tuple(map(bytes.fromhex, ids[:2]))
        old = (*addresses, 41, 1, 2, 1, 3, 2, 20, 21, 22, 23, 24, 0)
        fresh = (*addresses, 42, 1, 3, 1, 3, 2, 40, 41, 42, 43, 44, 1)
        check = fixture['check_width_receipt']
        check(old, ids, 41, 1, 3, 2, 0)
        check(fresh, ids, 42, 1, 3, 2, 1, epoch=3)
        for row in (old, (*fresh[:2], 41, *fresh[3:]), (*fresh[:4], 2, *fresh[5:]),
                    (*fresh[:13], 0)):
            with self.subTest(row=row), self.assertRaises(AssertionError):
                check(row, ids, 42, 1, 3, 2, 1, epoch=3)


    def test_restart_requires_one_fresh_owner_and_the_unchanged_peer(self):
        ids = [('01' * 16, '02' * 16), ('04' * 16, '05' * 16)]
        check = fixture['check_restart_receipts']
        for held in (0, 1):
            who = tuple(map(bytes.fromhex, ids[held]))
            peer = tuple(map(bytes.fromhex, ids[1 - held]))
            fresh = (*who, 43, 1, 3, 1, 3, 2, 20, 21, 22, 23, 24, 1)
            survivor = (*peer, 42, 1, 2, 1, 3, 2, 40, 41, 42, 43, 44, 1)
            check([fresh, survivor], ids, held, 43, 42)
            remounted = (*survivor[:2], 44, survivor[3], 3, *survivor[5:])
            check([fresh, remounted], ids, held, 43, 44, peer_epoch=3)
            with self.assertRaises(AssertionError):
                check([fresh, survivor], ids, held, 43, 44, peer_epoch=3)
            stale = (*who, 41, 1, 2, *fresh[5:])
            for rows in ([stale, survivor], [survivor, fresh], [fresh, survivor, stale]):
                with self.subTest(held=held, rows=rows), self.assertRaises((AssertionError, ValueError)):
                    check(rows, ids, held, 43, 42)


class AcknowledgedCrashCheckTest(unittest.TestCase):
    def run_check(self, case, owner):
        check = fixture['check_acknowledged_write_after_owner_kill']
        with patch.dict(check.__globals__, exact=case.exact):
            check(case, 0, owner, ord('W'))

    def test_kills_before_reopening_and_checks_cold_bytes(self):
        case = Mock()
        selected = [b'new'] * 3
        case.choices.return_value = selected
        owner = Mock(returncode=-signal.SIGKILL)
        self.run_check(case, owner)
        self.assertEqual(case.mock_calls, [
            call.choices(0), call.kill(0, owner), call.choices(0),
            call.mount(0, writable=False), call.check_alpha(0, ord('W')),
            call.read(0, 'beta'), call.exact(case.read.return_value, b'C' * fixture['GRAIN']),
            call.grain(0, 0, ord('A')), call.grain(0, 1, ord('B')), call.grain(0, 2, ord('C')),
            call.stop(0, case.mount.return_value), call.choices(0),
        ])

    def test_refuses_a_clean_exit_or_a_changed_selector_before_reopen(self):
        for status, after in ((0, [b'new'] * 3), (-signal.SIGKILL, [b'old'] * 3)):
            with self.subTest(status=status, after=after):
                case = Mock()
                case.choices.side_effect = [[b'new'] * 3, after]
                with self.assertRaises(AssertionError):
                    self.run_check(case, Mock(returncode=status))
                case.mount.assert_not_called()


class BrokerDirectoryTest(unittest.TestCase):
    def test_namespace_lock_survives_socket_unlink(self):
        # Short path for AF_UNIX on both local and disposable test hosts.
        with tempfile.TemporaryDirectory(dir='/tmp', prefix='tidefs-name-') as name:
            path = pathlib.Path(name) / 'write.sock'
            contender = """
import fcntl, os, sys
fd = os.open(sys.argv[1], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
try:
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
except BlockingIOError:
    sys.exit(7)
"""

            def attempt():
                return sp.run([sys.executable, '-c', contender, name], capture_output=True, timeout=3)

            directory = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
            try:
                fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
                with socket.socket(socket.AF_UNIX) as first, socket.socket(socket.AF_UNIX) as client:
                    first.settimeout(3)
                    client.settimeout(3)
                    first.bind(str(path))
                    first.listen()
                    client.connect(str(path))
                    accepted, _ = first.accept()
                    with accepted:
                        accepted.settimeout(3)
                        path.unlink()
                        self.assertFalse(path.exists())
                        # The accepted channel is still usable even without
                        # the name. A cooperating broker still cannot lock the directory.
                        client.sendall(b'X')
                        self.assertEqual(accepted.recv(1), b'X')
                        child = attempt()
                        self.assertEqual((child.returncode, child.stderr), (7, b''))
            finally:
                os.close(directory)
            child = attempt()
            self.assertEqual((child.returncode, child.stderr), (0, b''))


if __name__ == '__main__':
    unittest.main()
