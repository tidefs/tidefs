#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check compact zero retention after writes on the mounted Linux owner."""

import argparse
from contextlib import ExitStack
from hashlib import file_digest
import json
import os
from pathlib import Path
from random import Random
import shutil
import subprocess as sp
from tempfile import TemporaryDirectory

from overlap_fixture import PAGE, WHOLE, open_reader, sample
from run import Pool, configure, require_private_runtime

ZERO = bytes(WHOLE)
BOUND = 16 << 10
FIELDS = ('hits', 'misses', 'miss_requested_bytes', 'fills', 'fill_bytes',
          'invalidations', 'invalidated_bytes', 'evictions', 'evicted_bytes',
          'scan_bypasses', 'file_refreshes', 'file_refresh_bytes', 'sibling_grants')


def digest(path):
    with path.open('rb') as f:
        return file_digest(f, 'sha256').hexdigest()


def checked_read(fd, body, discard):
    if discard:
        # Round up for the extending-write control's last partial page.
        os.posix_fadvise(fd, 0, (len(body) + PAGE - 1) // PAGE * PAGE, os.POSIX_FADV_DONTNEED)
    assert os.pread(fd, len(body), 0) == body, (fd, len(body))


def measurement(pool):
    activity, resident, charge = sample(pool)
    return {k: activity[k] for k in FIELDS}, dict(charge=charge, **resident)


def delta(old, new):
    return {k: new[k] - old[k] for k in old}


def overwrite(writer, offset, data):
    assert os.pwrite(writer, data, offset) == len(data), (offset, len(data))
    os.fsync(writer)


def check_read_only(pool, tag, files):
    pool.mount(f'verify-{tag}', '--read-only', '--options', 'noatime')
    assert os.statvfs(pool.mnt).f_flag & os.ST_RDONLY
    for name, body in files.items():
        assert (pool.mnt / name).read_bytes() == body, name
    pool.export()


def workload(pool, tag, anchors, targets, arrivals, case, discard):
    pool.mount(tag, '--options', 'noatime')
    selected = dict(list(anchors.items())[:case])
    files = selected | targets | arrivals
    rows = {}
    with ExitStack() as stack:
        fds = {name: (open_reader(stack, pool, name) if discard else stack.enter_context(
            (pool.mnt / name).open('rb', buffering=0)).fileno()) for name in files}
        writers = {name: stack.enter_context((pool.mnt / name).open('r+b', buffering=0)).fileno()
                   for name in targets}
        previous, initial = measurement(pool)
        assert initial['charge'] == 0

        def sweep(label, sequence):
            nonlocal previous
            for name in sequence:
                checked_read(fds[name], files[name], discard)
            after, resident = measurement(pool)
            change = delta(previous, after)
            if discard:
                assert change['hits'] + change['misses'] == len(sequence), (label, change)
                assert change['miss_requested_bytes'] == change['misses'] * WHOLE, change
            assert change['sibling_grants'] == 0
            rows[label] = dict(reads=len(sequence), activity=change, resident=resident)
            previous = after
            return resident

        for i in range(3):
            sweep(f'prime-dense-{i}', selected)
        for i in range(2):
            warm = sweep(f'prime-zero-{i}', targets)
        assert warm['zero_files'] == len(targets), (tag, warm)
        order = list(selected)
        Random(94).shuffle(order)
        for i, size in enumerate((7, PAGE, BOUND, 7)):
            for fd in writers.values():
                overwrite(fd, WHOLE - size, ZERO[:size])
            after, now = measurement(pool)
            change = delta(previous, after)
            assert change['misses'] == change['fills'] == change['file_refreshes'] == 0, change
            assert change['invalidated_bytes'] == change['evictions'] == 0, change
            rows[f'write-{i}'] = dict(writes=len(targets), write_bytes=size * len(targets),
                                      activity=change, resident=now)
            previous = after
            if case == 127 and i == 2:
                sweep('new-dense-1', arrivals)
                sweep('new-dense-2', arrivals)
                sweep('dense-return', order)
            sweep(f'zero-return-{i}', targets)
        for fd in (fds[name] for name in targets):
            assert os.pread(fd, PAGE, WHOLE - 7) == ZERO[:7]
            assert os.pread(fd, 1, WHOLE) == b''
    pool.export()
    check_read_only(pool, tag, files)
    return dict(phases=rows, short_reads=len(targets), eof_reads=len(targets), verified_files=len(files))


def controls(pool, tag, cases):
    pool.mount(tag, '--options', 'noatime')
    results, expected = {}, {}
    for name, (body, offset, data) in cases.items():
        with (pool.mnt / name).open('r+b', buffering=0) as writer, ExitStack() as stack:
            fd = open_reader(stack, pool, name)
            checked_read(fd, body, True)
            checked_read(fd, body, True)
            previous, resident = measurement(pool)
            overwrite(writer.fileno(), offset, data)
            after, written = measurement(pool)
            change = delta(previous, after)
            if name == 'dense-control':
                assert change['file_refreshes'] == 1 and change['file_refresh_bytes'] == len(data), change
                assert written['charge'] == resident['charge'] and change['invalidations'] == 0, change
            else:
                assert change['invalidations'] == 1 and change['invalidated_bytes'] == 0, (name, change)
                assert written['zero_files'] == resident['zero_files'] - 1
            out = body[:offset] + data + body[offset + len(data):]
            assert os.fstat(fd).st_size == len(out)
            checked_read(fd, out, True)
            later, _ = measurement(pool)
            reads = delta(after, later)
            # Linux can split the read across the old 128 KiB boundary.
            if name == 'extend-control':
                assert reads['misses'] >= 1 and reads['miss_requested_bytes'] >= len(out), reads
            else:
                assert reads['misses'] == int(name != 'dense-control'), (name, reads)
            assert reads['hits'] == int(name == 'dense-control'), (name, reads)
            assert os.pread(fd, PAGE, len(out) - 7) == out[-7:]
            assert os.pread(fd, 1, len(out)) == b''
            expected[name] = out
            results[name] = dict(written=change, reread=reads, eof=len(out))
    pool.export()
    check_read_only(pool, tag, expected)
    return dict(controls=results, exact_reads=3 * len(cases), short_reads=len(cases),
                eof_reads=len(cases), verified_files=len(cases))


def run(before, trial, scratch):
    require_private_runtime()
    assert os.sysconf('SC_PAGE_SIZE') == PAGE
    configure('one')
    anchors = {f'anchor-{i}': bytes([i + 1]) * WHOLE for i in range(127)}
    arrivals = {f'arrival-{i}': bytes([i + 129]) * WHOLE for i in range(8)}
    targets = {f'zero-{i}': ZERO for i in range(16)}
    cases = {'dense-control': (b'\xd2' * WHOLE, WHOLE - 7, ZERO[:7]),
             'nonzero-control': (ZERO, WHOLE - 7, ZERO[:6] + b'X'),
             'extend-control': (ZERO, WHOLE - 1, ZERO[:2]),
             'large-control': (ZERO, WHOLE - BOUND - 1, ZERO[:BOUND + 1])}
    with TemporaryDirectory(prefix='zero-overwrite-', dir=scratch) as root:
        pool = Pool(before, Path(root) / 'pool', b'z')
        try:
            pool.seed()
            pool.mount('seed-zero', '--options', 'noatime')
            seed = anchors | targets | arrivals | {name: row[0] for name, row in cases.items()}
            for name, body in seed.items():
                with (pool.mnt / name).open('xb') as f:
                    assert f.write(body) == len(body)
            sp.run(['sync', '-f', pool.mnt], check=True, timeout=120)
            pool.export()
            master = Path(root) / 'seed.member'
            pool.member.rename(master)
            seal = digest(master)
            for reverse in (False, True):
                builds = [('before', before), ('trial', trial)]
                modes = [(63, True), (127, True), (63, False), (127, False), None]
                if reverse:
                    builds.reverse()
                    modes.reverse()
                for mode in modes:
                    for build, pool.cli in builds:
                        case, discard = mode or (0, True)
                        tag = f'{int(reverse)}-{build}-{case}-{int(discard)}'
                        assert not pool.member.exists()
                        shutil.copyfile(master, pool.member)
                        assert digest(pool.member) == seal
                        result = workload(pool, tag, anchors, targets, arrivals, case, discard) if mode else controls(pool, tag, cases)
                        pool.member.unlink()
                        print(json.dumps(dict(reverse=reverse, build=build, anchors=case, discard=discard,
                                              **result)), flush=True)
            assert digest(master) == seal
        finally:
            pool.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ('before', 'trial', 'scratch'):
        parser.add_argument(key, type=lambda s: Path(s).resolve(strict=True))
    args = parser.parse_args()
    assert __debug__ and not args.before.samefile(args.trial)
    run(args.before, args.trial, args.scratch)
