# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Split the canonical USER_COPY read path around its exact queue tag."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import signal

spec = importlib.util.spec_from_file_location('phases', Path(__file__).with_name('span-phases.py'))
phases = importlib.util.module_from_spec(spec)
spec.loader.exec_module(phases)
fixture = phases.fixture
SIZE = phases.SIZE

# The canonical fixture has one queue (0), depth eight. TideFS encodes the
# command in user_data bits 16..31 and the tag in the low 16 bits.
FETCH = 0x20 << 16
COMMIT = 0x21 << 16
DEPTH = 8
SLOT_BASE = 0x80000000
SLOT_SHIFT = 25
RING = re.compile(r'^ring (\S+), req \S+, user_data (0x[0-9a-f]+), ')
COPY = re.compile(r'^sys_pwrite64\(fd: ([0-9a-fx]+), .*?, count: ([0-9a-fx]+), pos: ([0-9a-fx]+)\)$')
COPY_OUT = re.compile(r'^sys_pwrite64 -> (0x[0-9a-f]+)$')


def events(server, fd):
    return [
        ('syscalls', 'sys_enter_pwrite64', f'common_pid == {server} && fd == {fd}'),
        ('syscalls', 'sys_exit_pwrite64', f'common_pid == {server}'),
        ('io_uring', 'io_uring_submit_req',
         f'common_pid == {server} && user_data >= {COMMIT} && user_data < {COMMIT + DEPTH}'),
        ('io_uring', 'io_uring_complete',
         f'(user_data >= {FETCH} && user_data < {FETCH + DEPTH}) || '
         f'(user_data >= {COMMIT} && user_data < {COMMIT + DEPTH})'),
    ]


def slot_fd(server, disk):
    char = str(disk).replace('/dev/ublkb', '/dev/ublkc', 1)
    [fd] = [int(p.name) for p in Path(f'/proc/{server}/fd').iterdir() if os.readlink(p) == char]
    return fd


def attribute(text, client, server, fd, samples):
    rows = []
    request = None
    last = 0
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith('#'):
            continue
        match = phases.ROW.fullmatch(line)
        assert match, line
        tid, sec, frac, payload = match.groups()
        tid = int(tid)
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        assert stamp >= last, line
        last = stamp
        syscall = phases.SYSCALL.match(payload)
        if syscall and syscall[1]:
            assert tid == client and request is None, line
            request = {'start': stamp}
            ready = []
            continue
        if request is None:
            continue
        if syscall:
            assert tid == client and int(syscall[2], 16) == SIZE, line
            tag = request['tag']
            fetch, = [t for ring, token, t in ready
                      if ring == request['ring'] and token in (FETCH + tag, COMMIT + tag)]
            names = ('start', 'fetched', 'backend_entry', 'backend_exit', 'copy_entry', 'copy_exit', 'commit', 'end')
            request.update(fetched=fetch, end=stamp)
            marks = [request[n] for n in names]
            assert marks == sorted(marks), request
            rows.append([b - a for a, b in zip(marks, marks[1:])])
            request = None
            continue
        event, sep, fields = payload.partition(': ')
        if sep and event.startswith('io_uring_'):
            parsed = RING.match(fields)
            assert parsed, line
            ring, raw = parsed.groups()
            token = int(raw, 16)
            if event == 'io_uring_complete':
                assert re.search(r'\bresult 0\b', fields), line
                ready.append((ring, token, stamp))
            else:
                assert event == 'io_uring_submit_req' and tid == server and 'commit' not in request, line
                assert 'opcode URING_CMD' in fields and token == COMMIT + request['tag'], line
                request.update(commit=stamp, ring=ring)
        elif event in ('backend_entry', 'backend_exit'):
            assert tid == server and event not in request, line
            request[event] = stamp
        elif payload.startswith('sys_pwrite64'):
            assert tid == server, line
            incoming = COPY.fullmatch(payload)
            if incoming:
                found, length, offset = (int(value, 16 if value.startswith('0x') else 10)
                                         for value in incoming.groups())
                assert found == fd and length == SIZE and 'copy_entry' not in request, line
                tag, tail = divmod(offset - SLOT_BASE, 1 << SLOT_SHIFT)
                assert not tail and 0 <= tag < DEPTH, line
                request.update(copy_entry=stamp, tag=tag)
            else:
                outgoing = COPY_OUT.fullmatch(payload)
                assert outgoing and int(outgoing[1], 16) == SIZE and 'copy_exit' not in request, line
                request['copy_exit'] = stamp
    assert request is None and len(rows) == samples, len(rows)
    fields = ('to_fetch_cqe', 'fetch_to_backend', 'backend', 'backend_to_slot', 'slot_write',
              'slot_to_commit_submit', 'commit_submit_to_return')
    totals = [sum(col) / samples / 1000 for col in zip(*rows)]
    return dict(zip(fields, totals, strict=True), client=sum(totals), outer=sum(totals) - totals[2])


def run(control, candidate, work, samples, trials):
    _, _, args, data = fixture.fixture(control, work, False)
    for trial in range(1, trials + 1):
        arms = ('control', 'span') if trial % 2 else ('span', 'control')
        for arm in arms:
            command = args if arm == 'control' else [candidate, *args[1:]]
            cli = command[0]
            with fixture.attach(command, work / f'{arm}-{trial}.log', with_pid=True) as (disk, server):
                assert Path(f'/proc/{server}/exe').resolve(strict=True) == cli
                fd = slot_fd(server, disk)
                fixture.measure(disk, data, SIZE, (0,))
                rng = random.Random(301 + SIZE)
                offsets = [rng.randrange(0, len(data), SIZE) for _ in range(samples)]
                before = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                with phases.trace(cli, os.getpid(), server, False, events(server, fd)) as instance:
                    measured = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                    raw = phases.collect(instance, work / f'{arm}-{trial}.trace')
                after = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                split = attribute(raw, os.getpid(), server, fd, samples)
                print(json.dumps(dict(arm=arm, trial=trial, before=before, measured=measured,
                                      after=after, mean_us=split)), flush=True)


def main():
    signal.signal(signal.SIGTERM, phases.interrupted)
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('control', 'candidate', 'scratch'):
        parser.add_argument(name, type=Path)
    parser.add_argument('--samples', type=int, choices=(256, 512, 1024, 2048), default=1024)
    parser.add_argument('--trials', type=int, choices=(1, 2, 3), default=3)
    opts = parser.parse_args()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    control, candidate = [p.resolve(strict=True) for p in (opts.control, opts.candidate)]
    work = opts.scratch.resolve()
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    print(fixture.command('sha256sum', control, candidate), flush=True)
    print(fixture.command('uname', '-r'), flush=True)
    work.mkdir(mode=0o700)
    run(control, candidate, work, opts.samples, opts.trials)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
