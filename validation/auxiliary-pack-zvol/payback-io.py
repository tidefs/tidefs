# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute member and pack I/O in a separate traced fresh-pack lifecycle."""
import argparse
from bisect import bisect_right
from collections import Counter
import importlib.util
import json
import os
from pathlib import Path
import random
import re

spec = importlib.util.spec_from_file_location('payback', Path(__file__).with_name('payback.py'))
payback = importlib.util.module_from_spec(spec)
spec.loader.exec_module(payback)
fixture = payback.fixture
STAMP = re.compile(r'^\s*(\d+)\s+(\d+)\.(\d{1,9}) (.+)$')
FD_CALL = re.compile(r'^(pread64|pwrite64|write|writev|fsync|fdatasync)\(\d+<([^>]+)>(?:\(deleted\))?[,)]')
END = re.compile(r'\)\s+= (-?\d+)')
READ = re.compile(r'pread64\(\d+<[^>]+>,\s*.*?,\s*(\d+),\s*(\d+)\)\s+= (\d+)')


def events(trace):
    unfinished = {}
    with trace.open() as stream:
        for line in stream:
            match = STAMP.fullmatch(line.rstrip())
            assert match, line
            tid, seconds, fraction, call = match.groups()
            stamp = int(seconds) * 10**9 + int(fraction.ljust(9, '0'))
            if call.endswith('<unfinished ...>'):
                assert tid not in unfinished, line
                unfinished[tid] = (stamp, call.removesuffix('<unfinished ...>').rstrip())
                continue
            if call.startswith('<... '):
                stamp, prefix = unfinished.pop(tid)
                match = re.fullmatch(r'<\.\.\. (\w+) resumed>(.*)', call)
                assert match and prefix.startswith(match[1] + '('), (prefix, call)
                call = prefix + match[2]
            yield int(tid), stamp, call
    assert not unfinished, unfinished


def attribute(member, packs, trace, server, intervals):
    start_times = [start for start, _ in intervals]
    foreground = [Counter() for _ in intervals]
    # Append-only root slots, using the same geometry as backing_counts().
    block = fixture.BLOCK
    backup = member.stat().st_size - (1 << 20)
    root_starts = {base + slot * block for base in (0, backup) for slot in (1, 2)}
    thread_totals = Counter()
    pack_prefix = str(packs) + '/'
    for tid, stamp, call in events(trace):
        fd = FD_CALL.match(call)
        if not fd:
            continue  # Non-file descriptors, e.g. the ublk control socket.
        op, path = fd.groups()
        if path == str(member):
            dest = 'member'
        elif path.startswith(pack_prefix):
            dest = 'pack'
        else:
            continue
        end = END.search(call)
        assert end and int(end[1]) >= 0, call
        thread = 'server' if tid == server else 'other'
        thread_totals[f'{thread}_{dest}_{op}'] += 1
        if op in ('pread64', 'pwrite64', 'write', 'writev'):
            thread_totals[f'{thread}_{dest}_{op}_bytes'] += int(end[1])
        i = bisect_right(start_times, stamp) - 1
        if tid != server or i < 0 or stamp > intervals[i][1]:
            continue
        assert op == 'pread64', call
        read = READ.fullmatch(call)
        assert read and read[1] == read[3], call
        offset, length = int(read[2]), int(read[3])
        if dest == 'pack':
            kind = 'pack_header_read' if offset == 0 else 'pack_body_read'
        elif offset in root_starts:
            kind = 'member_root_read'
        else:
            assert (1 << 20) <= offset < backup, call
            kind = 'member_arena_read'
        foreground[i][kind] += 1
        foreground[i][kind + '_bytes'] += length
    assert all(row['member_root_read'] > 0 and row['member_arena_read'] > 0 for row in foreground)
    return foreground, dict(thread_totals)


def summarize(rows):
    assert rows
    return {key: round(sum(row[key] for row in rows) / len(rows), 3)
            for key in sorted(set().union(*rows))}


def compare(cli, work):
    for i, order in enumerate((('member', 'pack'), ('pack', 'member')), 1):
        run = work / f'pair-{i}'
        run.mkdir(mode=0o700)
        member, packs, args, data = fixture.fixture(cli, run, False)
        rng = random.Random(901 + i)
        offsets = [rng.randrange(0, len(data), payback.SIZE) for _ in range(2 * payback.WINDOW)]
        for arm in order:
            assert not list(packs.iterdir())
            dest = packs if arm == 'pack' else None
            log, trace = run / f'{arm}.log', run / f'{arm}.trace'
            intervals = []
            with fixture.attach(args, log, dest, trace, with_pid=True,
                                trace_calls='pread64,pwrite64,write,writev,fsync,fdatasync') as (disk, server):
                assert Path(f'/proc/{server}/exe').resolve(strict=True) == cli
                # The tracer must not insert a wait for pack readiness.
                payback.reads(disk, data, offsets, intervals=intervals)
            assert not list(packs.iterdir())
            rows, thread_totals = attribute(member, packs, trace, server, intervals)
            touched = [j for j, row in enumerate(rows) if row['pack_header_read'] or row['pack_body_read']]
            assert bool(touched) == bool(dest)
            if dest:
                report = log.read_text()
                stats = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* error=None$', report, re.M)
                assert stats and int(stats[1]) > 0, report
                assert thread_totals.get('other_pack_pwrite64_bytes', 0) + thread_totals.get('other_pack_write_bytes', 0) > 0, thread_totals
            result = dict(pair=i, arm=arm, exact=len(rows), first_pack_read=touched[0] + 1 if touched else None,
                          no_pack_reads=len(rows)-len(touched),
                          late_mean=summarize(rows[-payback.WINDOW:]), traced_thread_totals=thread_totals)
            (run / f'{arm}-io.json').write_text(json.dumps(dict(result, rows=rows)))
            print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    opts = parser.parse_args()
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), fixture.command('strace', '-V').splitlines()[0], flush=True)
    compare(cli, work)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
