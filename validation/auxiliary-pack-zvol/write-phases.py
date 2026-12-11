# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Attribute direct canonical ublk writes without changing the product path."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import random
import re


def sibling(name):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f'{name}.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


durable = sibling('durable-neighbor')
profile = sibling('profile')
fixture, placement = durable.fixture, durable.placement


def probes(cli, client, server, member):
    symbols = fixture.command('nm', '-nC', '--defined-only', cli).splitlines()

    def address(matches):
        [symbol] = [line for line in symbols if matches(line)]
        return hex(int(symbol.split()[0], 16))

    backend = address(lambda s: '::CanonicalVolumeBackend as ' in s and s.endswith('>::write_blocks'))
    member_fds = []
    for path in Path(f'/proc/{server}/fd').iterdir():
        try:
            if path.samefile(member):
                member_fds.append(int(path.name))
        except FileNotFoundError:
            continue
    assert member_fds, member
    member_fd = ' || '.join(f'args.fd == {fd}' for fd in member_fds)
    raw_member_fd = ' || '.join(f'args.args[0] == {fd}' for fd in member_fds)
    phases = ('begin_edit', 'publish_volume_edit')
    text = f'''
tracepoint:syscalls:sys_enter_pwritev,tracepoint:syscalls:sys_enter_pwritev2
/tid == {client} && @ready/ {{ @start = nsecs; }}
uprobe:{cli}:{backend} /tid == {server} && @start/ {{
    if (@enter) {{ @mismatch = count(); }}
    @enter = nsecs;
}}
uretprobe:{cli}:{backend} /tid == {server} && @enter/ {{
    @exit = nsecs;
    @backends += 1;
}}
tracepoint:raw_syscalls:sys_enter /tid == {server} && @enter && !@exit/ {{
    // x86-64 pwrite64. The raw tracepoint observes calls even when the
    // named pwrite64 tracepoint omits them on the tested kernel.
    if (args.id == 18) {{
        @positioned_writes = count();
        if ({raw_member_fd}) {{ @write_start = nsecs; @write_size = args.args[2]; }}
    }}
}}
tracepoint:raw_syscalls:sys_exit /tid == {server} && args.id == 18 && @write_start/ {{
    @io_ns["pwrite64"] = sum(nsecs - @write_start);
    @io_count["pwrite64"] = count();
    @io_bytes["pwrite64"] = sum(@write_size);
    if (args.ret != (int64)@write_size) {{ @bad_io = count(); }}
    @write_start = 0;
}}
'''
    for i, phase in enumerate(phases):
        point = address(lambda s: s.endswith('::LocalPool::' + phase))
        text += f'''
uprobe:{cli}:{point} /tid == {server} && @enter && !@exit/ {{ @at{i} = nsecs; }}
uretprobe:{cli}:{point} /tid == {server} && @at{i}/ {{
    @phase{i} += nsecs - @at{i}; @calls{i} += 1; @at{i} = 0;
}}
'''
    io = ('pread64', 'fsync', 'fdatasync')
    for op in io:
        sized = op == 'pread64'
        text += f'''
tracepoint:syscalls:sys_enter_{op} /tid == {server} && @enter && !@exit && ({member_fd})/ {{
    @io_start = nsecs;
    @size = {'args.count' if sized else '0'};
}}
tracepoint:syscalls:sys_exit_{op} /tid == {server} && @io_start/ {{
    @io_ns["{op}"] = sum(nsecs - @io_start);
    @io_count["{op}"] = count();
    {'@io_bytes["' + op + '"] = sum(@size);' if sized else ''}
    if (args.ret != (int64)@size) {{ @bad_io = count(); }}
    @io_start = 0;
}}
'''
    return text + f'''
tracepoint:syscalls:sys_exit_pwritev,tracepoint:syscalls:sys_exit_pwritev2
/tid == {client} && @start/ {{
    $end = nsecs;
    if (@start <= @enter && @enter <= @exit && @exit <= $end &&
        @backends == 1 && @calls0 == 1 && @calls1 == 1 && !@io_start && !@write_start &&
        @phase0 + @phase1 <= @exit - @enter && args.ret == {fixture.BLOCK}) {{
        printf("write %llu %llu %llu %llu %llu\\n", @enter - @start,
               @exit - @enter, $end - @exit, @phase0, @phase1);
    }} else {{ @mismatch = count(); }}
    @start = 0; @enter = 0; @exit = 0; @backends = 0;
    @phase0 = 0; @phase1 = 0; @calls0 = 0; @calls1 = 0;
}}
'''


def summarize(raw, count):
    maps = profile.trace_maps(raw)
    assert maps.get('@mismatch', 0) == maps.get('@bad_io', 0) == 0, maps
    assert maps['@positioned_writes'] == maps['@io_count']['pwrite64'], maps
    rows = []
    for line in raw.read_text().splitlines():
        if not line.strip():
            continue
        event = json.loads(line)
        if event['type'] == 'printf' and event['data'].startswith('write '):
            rows.append(tuple(map(int, event['data'].split()[1:])))
    assert len(rows) == count and all(len(row) == 5 for row in rows), (len(rows), maps)
    elapsed_order = sorted(rows, key=lambda row: sum(row[:3]))
    slow = elapsed_order[-((count + 9) // 10):]

    def report(group):
        spans = {'before_backend': [], 'backend': [], 'after_backend': [], 'begin_edit': [],
                 'publish_edit': [], 'other_backend': [], 'client': []}
        for before, backend, after, begin, publish in group:
            for key, ns in zip(spans, (before, backend, after, begin, publish,
                                       backend - begin - publish, before + backend + after)):
                spans[key].append(ns)
        return {key: sum(values) / len(values) / 1e6 for key, values in spans.items()}

    return dict(mean_ms=report(rows), slowest_decile_mean_ms=report(slow),
                member_syscalls=maps['@io_count'], member_bytes=maps['@io_bytes'],
                member_syscall_ms={k: v / 1e6 for k, v in maps['@io_ns'].items()})


def run_trial(cli, work, cpus, busy):
    writer, reader = work / 'writer', work / 'reader'
    writer.mkdir(parents=True, mode=0o700)
    reader.mkdir(mode=0o700)
    member, _, wargs, _ = fixture.fixture(cli, writer, False)
    _, packs, rargs, data = fixture.fixture(cli, reader, False, peer=True)
    order = list(range(0, fixture.SIZE, fixture.BLOCK))
    random.Random(606).shuffle(order)
    warm = list(range(0, fixture.SIZE, durable.CHUNK))
    rng = random.Random(1276)
    writer_log, reader_log = writer / 'serve.log', reader / 'serve.log'
    expected_hits = fixture.frame_reads(durable.CHUNK, warm)
    with fixture.attach(['taskset', '-c', str(cpus[0]), *wargs], writer_log, with_pid=True) as (wdev, wp):
        with fixture.attach(['taskset', '-c', str(cpus[1]), *rargs], reader_log, packs,
                            existing=(wdev,), with_pid=True) as (rdev, rp):
            placement.check_server(wp, cli, {cpus[0]})
            placement.check_server(rp, cli, {cpus[1]})
            fixture.wait_for_packs(packs, reader_log)
            with placement.client_affinity({cpus[1]}):
                fixture.measure(rdev, data, durable.CHUNK, warm, warm_offsets=())
            script = probes(cli, os.getpid(), wp, member)
            for phase in ('before', 'traced', 'after'):
                payload = rng.randbytes(fixture.SIZE)
                diagnostic = {}
                if phase == 'traced':
                    with profile.trace(work / 'write', None, script) as raw:
                        row, peer = durable.timed((wdev, rdev), payload, data, order, cpus, busy)
                    diagnostic = summarize(raw, len(order))
                else:
                    row, peer = durable.timed((wdev, rdev), payload, data, order, cpus, busy)
                reads = peer['reads'] if peer else 0
                whole, part = divmod(reads, len(warm))
                expected_hits += fixture.frame_reads(durable.CHUNK, warm) * whole
                expected_hits += fixture.frame_reads(durable.CHUNK, warm[:part])
                print(json.dumps(dict(batch=work.name, stage=phase, busy=busy, writer=row,
                                      peer=peer, **diagnostic)), flush=True)
    completed = re.findall(r'^UBLK_BARRIER_AUDIT \{.*"type":"FLUSH".*"result":"COMPLETED"',
                           writer_log.read_text(), re.M)
    assert len(completed) == 3 * len(order), writer_log.read_text()
    mark = re.search(r'^auxiliary pack reads=(\d+) fallbacks=0 .* error=None$', reader_log.read_text(), re.M)
    assert mark and int(mark[1]) == expected_hits and not list(packs.iterdir()), reader_log.read_text()
    with fixture.attach([*wargs, '--read-only'], writer / 'reopen.log') as disk:
        fixture.measure(disk, payload, durable.CHUNK, warm, warm_offsets=())
    print(f'{work.name}: full writer reopen exact, {mark[1]} verified peer frame hits, zero fallbacks', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--cpus', nargs=2, type=int, required=True)
    parser.add_argument('--trials', type=int, choices=range(1, 4), default=3)
    opts = parser.parse_args()
    if os.uname().machine != 'x86_64':
        parser.error('the member write probe requires the Linux x86-64 syscall ABI')
    if not set(opts.cpus) <= os.sched_getaffinity(0) or placement.topology(opts.cpus[0]) == placement.topology(opts.cpus[1]):
        parser.error('choose two allowed CPUs on different guest cores')
    cli, work = opts.cli.resolve(strict=True), opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    assert fixture.command('findmnt', '-rn', '-o', 'FSTYPE', '-T', work.parent) == 'ext4'
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), fixture.command('bpftrace', '--version'), opts.cpus, flush=True)
    for i in range(opts.trials):
        busy_first = bool(i % 2)
        for busy in (busy_first, not busy_first):
            run_trial(cli, work / f'{i + 1}-{int(busy)}', opts.cpus, busy)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
