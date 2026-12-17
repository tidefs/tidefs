#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check which unrelated operations pass a held inline direct read."""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import subprocess as sp
import tempfile
import threading

spec = importlib.util.spec_from_file_location('overlap', Path(__file__).with_name('fixed-overlap-read.py'))
overlap = importlib.util.module_from_spec(spec)
spec.loader.exec_module(overlap)
workload = overlap.workload
SPAN = overlap.SPAN
HOT = {'kernel': b'kernel-resident bytes\n' * 160, 'owner': b'owner-resident bytes\n' * 160}
ATTR = 'user.progress'
VALUE = b'unchanged metadata beside the direct read'
KINDS = ('worker', 'inline', 'kernel', 'owner', 'xattr')


def trace_sends(instance, ids, complete):
    raw = (instance / 'trace').read_text()
    sent = overlap.SEND.findall(raw)
    if complete:
        sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
        assert sizes and int(sizes[1]) == int(sizes[2]) == len(sent), raw[:1024]
        assert len({(c, u) for _, c, u, _ in sent}) == len(sent)
        assert len({c for _, c, _, _ in sent}) == 1, raw[:1024]
    return {name: dict(Counter(op for tid, _, _, op in sent if int(tid) == ids[name])) for name in ids}


def observe(pool, instance, probe, root, body, hold_inline, second_slot, same, credit, second_credit_test):
    gates = [(root / f'arm-{i}', root / f'ready-{i}', root / f'release-{i}') for i in range(2)]
    for tag, (arm, ready, release) in zip(('STALL', 'DISJOINT'), gates):
        os.mkfifo(release, 0o600)
        pool.env.update({f'TIDEFS_TEST_{tag}_ARM': str(arm), f'TIDEFS_TEST_{tag}_READY': str(ready),
                         f'TIDEFS_TEST_{tag}_RELEASE': str(release)})
    pool.env.update(LD_PRELOAD=str(probe), TIDEFS_TEST_STALL_MEMBER=str(pool.member),
                    TIDEFS_TEST_STALL_READ='1', TIDEFS_TEST_STALL_SECOND_READ='1')
    pool.mount(root.name, '--read-only', '--active-worker-limit', str(credit), '--options', 'noatime')
    try:
        with ExitStack() as stack:
            handles = {name: os.open(pool.mnt / (name if name in HOT else 'large'),
                                     os.O_RDONLY | (os.O_DIRECT if name not in HOT else 0))
                       for name in KINDS if name != 'xattr'}
            for fd in handles.values():
                stack.callback(os.close, fd)
                os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_RANDOM)
            if second_slot:
                third_fd = os.open(pool.mnt / 'large', os.O_RDONLY | os.O_DIRECT)
                stack.callback(os.close, third_fd)
            for name, value in HOT.items():
                assert os.pread(handles[name], 4096, 0) == value
            assert os.getxattr(handles['owner'], ATTR) == VALUE
            before = pool.activity(fills=2)
            os.posix_fadvise(handles['owner'], 0, 0, os.POSIX_FADV_DONTNEED)
            releases = [os.open(path, os.O_RDWR | os.O_NONBLOCK) for _, _, path in gates]
            for fd in releases:
                stack.callback(os.close, fd)
            workers = stack.enter_context(ThreadPoolExecutor(max_workers=len(KINDS) + 1))
            control = instance / 'tracing_on'
            start = {name: threading.Event() for name in KINDS}
            ids = {}

            def caller(name):
                ids[name] = threading.get_native_id()
                if not start[name].wait(12):
                    raise AssertionError(f'caller {name} was not released')
                if name in ('worker', 'inline'):
                    overlap.read(handles[name], 0 if name == 'worker' or same else overlap.OFFSET, body)
                elif name == 'xattr':
                    assert os.getxattr(handles['owner'], ATTR) == VALUE
                else:
                    assert os.pread(handles[name], 4096, 0) == HOT[name]

            names = tuple(name for name in KINDS if hold_inline or name != 'inline')
            jobs = {name: workers.submit(caller, name) for name in names}
            released = [False, False]

            def release(i):
                if not released[i]:
                    assert os.write(releases[i], b'g') == 1
                    released[i] = True

            try:
                assert overlap.wait_for(lambda: len(ids) == len(names), 5), ids
                event = instance / 'events/fuse/fuse_request_send'
                (event / 'filter').write_text(' || '.join(f'common_pid == {ids[name]}' for name in names))
                (instance / 'trace').write_text('')
                control.write_text('1')
                gates[0][0].touch(exist_ok=False)
                start['worker'].set()
                assert overlap.wait_for(lambda: gates[0][1].exists(), 6) and not jobs['worker'].done()
                report = pool.status()['mounted_read_cache']
                assert report['history']['fixed_reads_pending'] == 1, report
                if hold_inline:
                    gates[1][0].touch(exist_ok=False)
                    start['inline'].set()
                    assert overlap.wait_for(lambda: gates[1][1].exists(), 6) and not jobs['inline'].done()
                if second_slot:
                    history = pool.status()['mounted_read_cache']['history']
                    assert history['fixed_reads_pending'] == 2, history
                    # The third request still takes the inline path. Both
                    # existing member reads remain held throughout it.
                    workers.submit(overlap.read, third_fd, SPAN, body).result(timeout=3)
                    assert not jobs['worker'].done() and not jobs['inline'].done()
                    history = pool.status()['mounted_read_cache']['history']
                    assert history['fixed_reads_pending'] == 2, history
                consumers = ('kernel', 'owner', 'xattr')
                for name in consumers:
                    start[name].set()
                jobs['kernel'].result(timeout=3)
                # See both owner requests enter the kernel before checking
                # progress. Neither can be mistaken for an unscheduled caller.
                def owner_requests_sent():
                    sent = trace_sends(instance, ids, False)
                    return sent['owner'].get('FUSE_READ') == 1 and sent['xattr'].get('FUSE_GETXATTR') == 1

                assert overlap.wait_for(owner_requests_sent, 3), trace_sends(instance, ids, False)
                blocked = hold_inline and not second_slot
                if not blocked:
                    for name in ('owner', 'xattr'):
                        jobs[name].result(timeout=3)
                early = {name: jobs[name].done() for name in consumers}
                assert early == {'kernel': True, 'owner': not blocked, 'xattr': not blocked}, early
                assert not jobs['worker'].done()
                if hold_inline:
                    # Confirm the wait has a substantial window after both
                    # sends, then release only the inline read.
                    if blocked:
                        assert not overlap.wait_for(lambda: jobs['owner'].done() or jobs['xattr'].done(), .4)
                    assert not jobs['inline'].done()
                    release(1)
                    for name in ('inline', 'owner', 'xattr'):
                        jobs[name].result(timeout=3)
                assert not jobs['worker'].done()
                release(0)
                jobs['worker'].result(timeout=8)
            finally:
                control.write_text('0')
                for i in range(2):
                    release(i)
                for name in names:
                    start[name].set()
            sends = trace_sends(instance, ids, True)
            expected = {'worker': {'FUSE_READ': 1}, 'kernel': {}, 'owner': {'FUSE_READ': 1},
                        'xattr': {'FUSE_GETXATTR': 1}}
            if hold_inline:
                expected['inline'] = {'FUSE_READ': 1}
            assert sends == expected, sends
            after = pool.status()['mounted_read_cache']
            assert after['history']['fixed_reads_pending'] == after['history']['pending_fills'] == 0, after
            changes = {key: after['activity'][key] - before[key] for key in
                       ('fixed_reads_deferred', 'fixed_reads_inline_busy', 'fixed_reads_inline_pool_credit',
                        'hits', 'misses', 'fills')}
            assert changes == dict(fixed_reads_deferred=1 + int(second_slot),
                                   fixed_reads_inline_busy=int(hold_inline and (credit == 3 or not second_credit_test)),
                                   fixed_reads_inline_pool_credit=int(second_credit_test),
                                   hits=1, misses=0, fills=0), changes
            return dict(completed_while_held=early, fuse_requests=sends, activity_delta=changes)
    except BaseException:
        print((pool.row / f'{root.name}.log').read_text(), flush=True)
        raise
    finally:
        if pool.owner.poll() is None:
            pool.export()


def main(cli, scratch, rounds, shared_direct_slots):
    workload.require_private_runtime()
    workload.configure('one')
    roster = Path('/run/tidefs/worker-slots')
    roster.mkdir(mode=0o755)
    (roster / 'limit').write_text('3\n')
    for i in range(3):
        (roster / f'slot-{i}').touch(exist_ok=False)
    with tempfile.TemporaryDirectory(prefix='direct-inline-progress-', dir=scratch) as root, ExitStack() as stack:
        work = Path(root)
        pool = workload.Pool(cli, work / 'pool', b's')
        stack.callback(pool.close)
        pool.env['TIDEFS_CONTENT_CHUNK_SIZE'] = str(SPAN)
        pool.seed()
        pool.mount('seed-read-files')
        body = random.Random(420).randbytes(4 * SPAN)
        for name, value in {'large': body, **HOT}.items():
            path = pool.mnt / name
            with path.open('xb', buffering=0) as writer:
                assert writer.write(value) == len(value)
                os.fsync(writer.fileno())
        os.setxattr(pool.mnt / 'owner', ATTR, VALUE)
        pool.export()
        probe = work / 'stall.so'
        sp.run(['cc', '-std=c11', '-O2', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                '-o', probe, Path(__file__).with_name('stall.c'), '-ldl'], check=True, timeout=30)
        instance = stack.enter_context(overlap.reference.trace_instance())
        for seq in range(rounds):
            cases = [('one', False, False, 3), ('disjoint', True, False, 3), ('same', True, True, 3),
                     ('credit', True, False, 2)]
            for label, hold_inline, same, credit in cases if seq % 2 == 0 else reversed(cases):
                case = work / f'{seq}-{label}'
                case.mkdir()
                second_slot = shared_direct_slots and hold_inline and credit == 3
                result = observe(pool, instance, probe, case, body, hold_inline, second_slot,
                                 same, credit, shared_direct_slots and label == 'credit')
                print(json.dumps(dict(round=seq, label=label, second_slot=second_slot, **result)), flush=True)
        pool.env.pop('LD_PRELOAD')
        pool.mount('reimport', '--read-only', '--options', 'noatime')
        try:
            assert (pool.mnt / 'large').read_bytes() == body
            assert all((pool.mnt / name).read_bytes() == value for name, value in HOT.items())
            assert os.getxattr(pool.mnt / 'owner', ATTR) == VALUE
        finally:
            pool.export()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('tidefs', type=Path)
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--rounds', type=int, choices=range(1, 9), default=6)
    parser.add_argument('--shared-direct-slots', action='store_true')
    args = parser.parse_args()
    assert __debug__
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.shared_direct_slots)
