# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute saved member-span reads using a private Linux tracefs instance."""
import argparse
import contextlib
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import signal
import uuid

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
TRACEFS = Path('/sys/kernel/tracing')
ROW = re.compile(r'^\s*.*?-(\d+)\s+(?:\([^)]*\)\s+)?\[\d+\]\s+\S+\s+(\d+)\.(\d+):\s+(.*)$')
SYSCALL = re.compile(r'^sys_preadv2?(?:(\()| -> (0x[0-9a-f]+)$)')
SIZE = 128 * 1024


def append(path, text):
    fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CLOEXEC)
    try:
        command = (text + '\n').encode()
        assert os.write(fd, command) == len(command)
    finally:
        os.close(fd)


def addresses(cli):
    text = fixture.command('nm', '-nC', '--defined-only', cli)
    exe = [line.split() for line in fixture.command('readelf', '-lW', cli).splitlines()
           if line.strip().startswith('LOAD ') and ' E ' in line]
    assert exe and all(int(row[1], 16) == int(row[2], 16) for row in exe)
    backend = [row.split()[0] for row in text.splitlines()
               if '::CanonicalVolumeBackend as ' in row and row.endswith('>::read_blocks')]
    verifier = [row.split()[0] for row in text.splitlines() if row.endswith(' T tidefs_canonical_frame::verify')]
    assert len(backend) == len(verifier) == 1, (backend, verifier)
    return backend[0], verifier[0]


@contextlib.contextmanager
def trace(cli, client, server, with_verify, extra_events=()):
    backend, verifier = addresses(cli)
    group = 'tdspan_' + uuid.uuid4().hex[:12]
    instance = TRACEFS / 'instances' / group
    dynamic = TRACEFS / 'uprobe_events'
    registered = []
    instance.mkdir()
    try:
        (instance / 'tracing_on').write_text('0')
        (instance / 'trace_clock').write_text('mono')
        (instance / 'buffer_size_kb').write_text('4096')

        def enable(category, event, filter_):
            node = instance / 'events' / category / event
            (node / 'filter').write_text(filter_)
            (node / 'enable').write_text('1')

        for suffix in ('preadv', 'preadv2'):
            for call in ('enter', 'exit'):
                enable('syscalls', f'sys_{call}_{suffix}', f'common_pid == {client}')
        enable('sched', 'sched_switch', f'prev_pid == {server} || next_pid == {server}')
        for category, event, filter_ in extra_events:
            enable(category, event, filter_)
        probes = [('backend', backend)]
        if with_verify:
            probes.append(('verify', verifier))
        for name, at in probes:
            for kind, direction in (('p', 'entry'), ('r', 'exit')):
                event = f'{name}_{direction}'
                append(dynamic, f'{kind}:{group}/{event} {cli}:0x{at}')
                registered.append(event)
                enable(group, event, f'common_pid == {server}')
        (instance / 'trace').write_text('')
        (instance / 'tracing_on').write_text('1')
        yield instance
    finally:
        (instance / 'tracing_on').write_text('0')
        try:
            instance.rmdir()
        finally:
            for name in registered:
                append(dynamic, f'-:{group}/{name}')


def collect(instance, path):
    (instance / 'tracing_on').write_text('0')
    stats = '\n'.join(p.read_text() for p in (instance / 'per_cpu').glob('cpu*/stats'))
    lost = re.findall(r'^(?:overrun|commit overrun|dropped events):\s*(\d+)', stats, re.M)
    assert lost and not any(map(int, lost)), stats
    text = (instance / 'trace').read_text()
    path.write_text(text)
    return text


def attribute(text, client, server, samples, with_verify):
    requests = []
    start = entered = away = verifying = None
    prev_stamp = 0
    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith('#'):
            continue
        match = ROW.fullmatch(line)
        assert match, line
        tid, sec, frac, payload = match.groups()
        syscall = SYSCALL.match(payload)
        if syscall:
            event = 'enter' if syscall[1] else 'exit'
            fields = syscall[2]
        else:
            event, fields = payload.split(': ', 1)
        tid = int(tid)
        stamp = int(sec) * 10**9 + int(frac.ljust(9, '0'))
        assert stamp >= prev_stamp, line
        prev_stamp = stamp
        if event == 'enter':
            assert tid == client and start is None, line
            start = stamp
            first = last = None
            inside = segments = off_cpu = verification = calls = verify_off_cpu = 0
        elif start is not None:
            if event == 'backend_entry':
                assert tid == server and entered is None, line
                entered = stamp
                if first is None:
                    first = stamp
            elif event == 'backend_exit':
                assert tid == server and entered is not None and away is verifying is None, line
                inside += stamp - entered
                last = stamp
                segments += 1
                entered = None
            elif event == 'sched_switch' and entered is not None:
                if f'prev_pid={server} ' in fields:
                    assert away is None, line
                    away = stamp
                if f'next_pid={server} ' in fields:
                    assert away is not None, line
                    off_cpu += stamp - away
                    if verifying is not None:
                        verify_off_cpu += stamp - away
                    away = None
            elif event == 'verify_entry' and entered is not None:
                assert tid == server and verifying is None and away is None, line
                verifying = stamp
            elif event == 'verify_exit' and entered is not None:
                assert tid == server and verifying is not None and away is None, line
                verification += stamp - verifying
                calls += 1
                verifying = None
            elif event == 'exit':
                assert tid == client and first is not None and last is not None, line
                assert entered is away is verifying is None and segments > 0, line
                assert int(fields, 16) == SIZE, line
                assert 0 <= off_cpu <= inside <= last - first <= stamp - start, line
                assert 0 <= verify_off_cpu <= min(verification, off_cpu) and verification <= inside
                assert calls > 0 if with_verify else calls == 0, line
                requests.append(dict(client=stamp-start, before=first-start, backend=inside,
                                     between=last-first-inside, after=stamp-last, off_cpu=off_cpu,
                                     verify=verification, verify_off_cpu=verify_off_cpu,
                                     verifier_calls=calls, segments=segments))
                start = None
    assert start is None and len(requests) == samples, len(requests)
    return {k: round(sum(row[k] for row in requests) / samples / (1 if k in ('verifier_calls', 'segments') else 1000), 3)
            for k in requests[0]}


def run(control, candidate, work, samples, trials):
    _, _, args, data = fixture.fixture(control, work, False)
    cmds = {'control': args, 'span': [candidate, *args[1:]]}
    for trial in range(1, trials + 1):
        arms = ('control', 'span') if trial % 2 else ('span', 'control')
        for arm in arms:
            cli = cmds[arm][0]
            with fixture.attach(cmds[arm], work / f'{arm}-{trial}.log', with_pid=True) as (disk, server):
                assert Path(f'/proc/{server}/exe').resolve(strict=True) == cli
                fixture.measure(disk, data, SIZE, (0,))
                rng = random.Random(301 + SIZE)
                offsets = [rng.randrange(0, len(data), SIZE) for _ in range(samples)]
                for verify in ((False, True) if trial % 2 else (True, False)):
                    label = 'verify' if verify else 'backend'
                    path = work / f'{arm}-{trial}-{label}.trace'
                    before = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                    with trace(cli, os.getpid(), server, verify) as instance:
                        measured = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                        raw = collect(instance, path)
                    after = fixture.measure(disk, data, SIZE, offsets, warm_offsets=())
                    split = attribute(raw, os.getpid(), server, samples, verify)
                    print(json.dumps(dict(arm=arm, trial=trial, probe=label, before=before,
                                          measured=measured, after=after, mean_us=split)), flush=True)


def interrupted(_signum, _frame):
    # Unwind the per-run probes and attachment on an ordinary timeout.
    raise SystemExit(1)


def main():
    signal.signal(signal.SIGTERM, interrupted)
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
