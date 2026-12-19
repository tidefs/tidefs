#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check import-scoped host cache admission on the mounted watch."""

import argparse
from contextlib import ExitStack
import fcntl
import json
import os
from pathlib import Path
import signal
import tempfile

from cache_watch import advised, checked_pread, identity, sample_row, scan, status, watch


FIELDS = ('mounted_cache_host_admission', 'mounted_cache_host_bypass_reason')


def observe(observer, pool, pinned, expected, control):
    row = sample_row(observer, pool, pinned)
    once = status(pool, activity_only=True)
    assert 'cache_watch' not in once, once
    assert (once['pool_uuid'], once['mounted_read_cache']['import_id']) == pinned, once
    for report in (status(pool), pool.status()):
        assert tuple(report[field] for field in FIELDS) == expected, report
    for report in (row, once):
        if control:
            assert not any(field in report for field in FIELDS), report
        else:
            assert tuple(report[field] for field in FIELDS) == expected, report
    return row['mounted_read_cache']['activity']


def read(pool):
    with pool.file.open('rb', buffering=0) as fd:
        advised(fd)
        for _ in range(3):
            checked_pread(fd, pool.payload)


def verify(pool, observer, pinned, expected, control, label, hits, fills):
    activity = observe(observer, pool, pinned, expected, control)
    assert (activity['hits'], activity['fills']) == (hits, fills), activity
    print(json.dumps(dict(phase=label, admission=expected[0], reason=expected[1],
                          hits=hits, fills=fills, fields_present=not control)), flush=True)


def run(cli, scratch, control, watch_cli):
    scan.require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='watch-admission-', dir=scratch) as root, ExitStack() as stack:
        a = scan.Pool(cli, Path(root) / 'a', b'a')
        b = scan.Pool(cli, Path(root) / 'b', b'b')
        stack.callback(b.close)
        stack.callback(a.close)
        a.seed()
        b.seed()
        mode = ('--read-only', '--options', 'noatime')
        a.mount('unconfigured', *mode)
        with watch(a, cli=watch_cli) as observer:
            verify(a, observer, identity(a), ('not_configured', None), control, 'unconfigured', 0, 0)
        a.export()

        policy = scan.configure('one')
        a.mount('reserved', *mode)
        read(a)
        with watch(a, cli=watch_cli) as observer:
            verify(a, observer, identity(a), ('reserved', None), control, 'reserved', 2, 1)

        b.mount('slots-busy', *mode)
        original = identity(b)
        read(b)
        with watch(b, 1000, cli=watch_cli) as observer:
            busy = ('bypassed', 'slots_busy')
            verify(b, observer, original, busy, control, 'other pool holds slot', 0, 0)
            a.export()
            with (policy / 'slot-0').open('rb') as slot:
                fcntl.flock(slot, fcntl.LOCK_EX | fcntl.LOCK_NB)
            read(b)
            verify(b, observer, original, busy, control, 'slot released', 0, 0)

            observer.send_signal(signal.SIGSTOP)
            try:
                _, stopped = os.waitpid(observer.pid, os.WUNTRACED)
                assert os.WIFSTOPPED(stopped), stopped
                b.export()
                b.mount('after-release', *mode)
                successor = identity(b)
                assert successor[0] == original[0] and successor[1] != original[1], successor
            finally:
                observer.send_signal(signal.SIGCONT)
            out, err = observer.communicate(timeout=10)
            assert observer.returncode == 1 and b'live Pool cache import changed' in err, (out, err)
            for line in out.splitlines():
                row = json.loads(line)
                assert row['mounted_read_cache']['import_id'] == original[1], row
                if not control:
                    assert tuple(row[field] for field in FIELDS) == busy, row

        read(b)
        with watch(b, cli=watch_cli) as observer:
            verify(b, observer, successor, ('reserved', None), control, 'fresh import', 2, 1)
        b.export()

        for limit, reason in (('0', 'policy_disabled'), ('invalid', 'policy_error')):
            (policy / 'limit').write_text(limit + '\n')
            b.mount(reason, *mode)
            read(b)
            with watch(b, cli=watch_cli) as observer:
                verify(b, observer, identity(b), ('bypassed', reason), control, reason, 0, 0)
            b.export()
    print(json.dumps(dict(verified_pools=2, successor_refused=True)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--control', action='store_true')
    parser.add_argument('--watch-cli', type=Path, help='use a different binary for the watch client')
    args = parser.parse_args()
    assert __debug__
    watch_cli = args.watch_cli.resolve(strict=True) if args.watch_cli else None
    run(args.cli.resolve(strict=True), args.scratch.resolve(strict=True), args.control, watch_cli)
