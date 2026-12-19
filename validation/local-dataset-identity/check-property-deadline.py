#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check property reads and write receipts against a paused Linux FUSE owner."""
import argparse
import json
from pathlib import Path
import signal
import subprocess as sp
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'mounted-ram-admission'))
from run import Pool, require_private_runtime


def while_owner_stopped(pool, args):
    start = time.monotonic()
    pool.owner.send_signal(signal.SIGSTOP)
    try:
        with sp.Popen([pool.cli, *args], env=pool.env, stdout=sp.PIPE, stderr=sp.PIPE, text=True) as proc:
            replied = True
            try:
                stdout, stderr = proc.communicate(timeout=6.75)
            except sp.TimeoutExpired:
                replied = False
            finally:
                pool.owner.send_signal(signal.SIGCONT)
            if not replied:
                try:
                    stdout, stderr = proc.communicate(timeout=12)
                except sp.TimeoutExpired:
                    proc.kill()
                    proc.communicate()
                    raise
            return replied, proc.returncode, stdout, stderr, time.monotonic() - start
    finally:
        pool.owner.send_signal(signal.SIGCONT)


def check(pool):
    name = pool.name
    uuid = pool.status()['pool_uuid'].replace('-', '')
    pool.ctl('filesystem', 'create', f'{name}/child')
    pool.ctl('volume', 'create', f'{name}/disk', '--size', '1MiB')
    pool.ctl('snapshot', 'create', f'{name}@saved')
    late = []
    for args, subject in (
        (['dataset', 'list', '--pool', name, '--json'], 'inventory'),
        (['pool', 'get', name, 'access.atime', '--json', '--devices', pool.member], 'property'),
        (['filesystem', 'get', f'{name}/child', 'identity.guid', '--json'], 'property'),
        (['volume', 'get', f'{name}/disk', 'identity.guid'], 'property'),
        (['snapshot', 'get', f'{name}@saved', 'snapshot.source_guid', '--json'], 'property'),
        (['device', 'get', name, pool.member, 'identity.guid', '--json'], 'property'),
        (['pool', 'list-props', name, '--family', 'access'], 'property'),
        (['filesystem', 'list-props', f'{name}/child', '--family', 'identity'], 'property'),
        (['volume', 'list-props', f'{name}/disk', '--family', 'identity'], 'property'),
    ):
        label = ' '.join(args[:2])
        before = pool.ctl(*args)
        replied, status, stdout, stderr, elapsed = while_owner_stopped(pool, args)
        print(f'{label}: before_resume={replied} exit={status} elapsed={elapsed:.2f}s', flush=True)
        if subject == 'property' and not replied and status == 0:
            late.append(label)  # Keep checking all routes on the unpatched binary.
        else:
            assert replied and status == 1, (args, stdout, stderr)
            reason = f'did not finish its {subject} reply within five seconds'
            if '--json' in args:
                report = json.loads(stdout)
                assert report['ok'] is False and report['owner_required'] is True, report
                assert report['pool_uuid'] == uuid and reason in report['error'], report
                assert not {'items', 'properties', 'property', 'value'} & report.keys(), report
            else:
                assert not stdout and uuid in stderr and reason in stderr, (stdout, stderr)
        after = pool.ctl(*args)
        if subject == 'property':
            assert after.strip() and after == before, (args, before, after)

    args = ['pool', 'set', name, 'access.atime=off']
    replied, status, stdout, stderr, elapsed = while_owner_stopped(pool, args)
    print(f'pool set: before_resume={replied} exit={status} elapsed={elapsed:.2f}s', flush=True)
    assert not replied and status == 0 and 'access.atime' in stdout, (stdout, stderr)
    readback = json.loads(pool.ctl('pool', 'get', name, 'access.atime', '--json'))
    assert readback['property'] == 'access.atime' and readback['value'] is False, readback
    assert not late, f'published late property replies: {late}'
    pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefsctl', type=Path)
    parser.add_argument('scratch', type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error('run with assertions enabled')
    require_private_runtime()
    with tempfile.TemporaryDirectory(prefix='property-readout-', dir=args.scratch.resolve(strict=True)) as work:
        pool = Pool(args.tidefsctl.resolve(strict=True), Path(work) / 'pool', b'p')
        try:
            pool.seed()
            pool.mount('live')
            check(pool)
        finally:
            pool.close()
