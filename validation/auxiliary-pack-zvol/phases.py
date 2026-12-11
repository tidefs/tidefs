# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Bracket backend reads inside exact, serial canonical ublk requests."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import random

spec = importlib.util.spec_from_file_location('server_profile', Path(__file__).with_name('profile.py'))
profile = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profile)
fixture = profile.fixture


def backend_address(cli):
    [address] = [row.split()[0] for row in fixture.command('nm', '-nC', '--defined-only', cli).splitlines()
                 if '::CanonicalVolumeBackend as ' in row and row.endswith('>::read_blocks')]
    return hex(int(address, 16))


def probes(cli, client, server):
    backend = backend_address(cli)
    return f'''
tracepoint:syscalls:sys_enter_preadv,tracepoint:syscalls:sys_enter_preadv2
/tid == {client} && @ready/ {{ @start = nsecs; }}
uprobe:{cli}:{backend} /tid == {server} && @start/ {{
    $now = nsecs;
    if (@entered) {{ @mismatch = count(); }}
    if (!@first) {{ @first = $now; }}
    @entered = $now;
}}
uretprobe:{cli}:{backend} /tid == {server} && @entered/ {{
    $now = nsecs;
    @inside += $now - @entered;
    @last = $now;
    @segments += 1;
    @entered = 0;
}}
tracepoint:syscalls:sys_enter_pread64 /tid == {server} && @entered/ {{
    @pread_start = nsecs; @pread_size = args.count;
}}
tracepoint:syscalls:sys_exit_pread64 /tid == {server} && @pread_start/ {{
    @preads[@pread_size] = count();
    @ns["pread"] = sum(nsecs - @pread_start);
    if (args.ret != (int64)@pread_size) {{ @short_pread = count(); }}
    @pread_start = 0;
}}
tracepoint:sched:sched_switch /@entered/ {{
    if (args.prev_pid == {server}) {{ @away = nsecs; }}
    if (args.next_pid == {server} && @away) {{
        @ns["backend_off_cpu"] = sum(nsecs - @away);
        @off_cpu_switches = count();
        @away = 0;
    }}
}}
tracepoint:syscalls:sys_exit_preadv,tracepoint:syscalls:sys_exit_preadv2
/tid == {client} && @start/ {{
    $end = nsecs;
    if (@start <= @first && @first <= @last && @last <= $end && @segments && !@entered && !@away && !@pread_start) {{
        @completed = count();
        @backend_segments[@segments] = count();
        @ns["client"] = sum($end - @start);
        @ns["before_backend"] = sum(@first - @start);
        @ns["backend"] = sum(@inside);
        @ns["between_backend"] = sum(@last - @first - @inside);
        @ns["after_backend"] = sum($end - @last);
        @returned[args.ret] = count();
    }} else {{ @mismatch = count(); }}
    @start = 0; @first = 0; @last = 0; @inside = 0; @segments = 0;
    @entered = 0; @away = 0; @pread_start = 0;
}}
'''


def summarize(raw, size, requests):
    maps = profile.trace_maps(raw)
    assert maps.get('@mismatch', 0) == maps.get('@short_pread', 0) == 0, maps
    assert maps['@completed'] == requests and maps['@returned'] == {str(size): requests}, maps
    ns = maps['@ns']
    assert ns['client'] == sum(ns[key] for key in ('before_backend', 'backend', 'between_backend',
                                                  'after_backend')), maps
    assert max(ns['pread'], ns.get('backend_off_cpu', 0)) <= ns['backend'], maps
    return {'mean_us_in_probe': {key: value / (requests * 1000) for key, value in ns.items()},
            'preads': maps['@preads'], 'off_cpu_switches': maps.get('@off_cpu_switches', 0),
            'backend_segments': maps['@backend_segments']}


def run(cli, work, samples, trials):
    _, packs, args, data = fixture.fixture(cli, work, False)
    for trial in range(1, trials + 1):
        for arm in (('member', 'pack') if trial % 2 else ('pack', 'member')):
            dest = packs if arm == 'pack' else None
            log = work / f'{arm}-{trial}.log'
            hits = 0
            with fixture.attach(args, log, dest, with_pid=True) as (disk, server):
                assert Path(f'/proc/{server}/exe').resolve(strict=True) == cli
                if dest:
                    fixture.wait_for_packs(packs, log)
                script = probes(cli, os.getpid(), server)
                for size in fixture.READ_SIZES:
                    rng = random.Random(301 + size)
                    offsets = [rng.randrange(0, fixture.SIZE, size) for _ in range(samples)]
                    warm = range(0, fixture.SIZE, size)
                    fixture.measure(disk, data, size, (0,), warm_offsets=warm)
                    hits += fixture.frame_reads(size, warm) + fixture.frame_reads(size, (0,))
                    path = work / f'{arm}-{trial}-{size}'
                    before = fixture.measure(disk, data, size, offsets, warm_offsets=())
                    # Scope on both Linux TIDs in the script, not with bpftrace -p.
                    with profile.trace(path, None, script) as raw:
                        measured = fixture.measure(disk, data, size, offsets, warm_offsets=())
                    after = fixture.measure(disk, data, size, offsets, warm_offsets=())
                    split = summarize(raw, size, samples)
                    hits += 3 * fixture.frame_reads(size, offsets)
                    print(json.dumps(dict(arm=arm, trial=trial, size=size, before=before,
                                          measured=measured, after=after, **split)), flush=True)
            if dest:
                report = log.read_text()
                # The kernel can split a request inside a frame. A split can
                # add a hit but must not remove one or cause a fallback.
                [count] = [line.split()[2].removeprefix('reads=') for line in report.splitlines()
                           if line.startswith('auxiliary pack reads=') and ' fallbacks=0 ' in line
                           and ' error=None' in line]
                assert int(count) >= hits, report
                assert not list(packs.iterdir()), report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--samples', type=int, default=2048)
    parser.add_argument('--trials', type=int, choices=range(1, 5), default=3)
    opts = parser.parse_args()
    if not 256 <= opts.samples <= 8192:
        parser.error('choose 256 to 8,192 reads per batch')
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), fixture.command('bpftrace', '--version'), flush=True)
    run(cli, work, opts.samples, opts.trials)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
