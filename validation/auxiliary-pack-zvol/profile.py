# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Sample the server CPU during exact canonical ublk reads."""
import argparse
from collections import Counter
import contextlib
import importlib.util
import json
import os
from pathlib import Path
import random
import signal
import subprocess as sp

spec = importlib.util.spec_from_file_location('fixture', Path(__file__).with_name('run.py'))
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)

HZ = 497


@contextlib.contextmanager
def trace(work, server, probes):
    script = work.with_suffix('.bt')
    raw, errors = work.with_suffix('.jsonl'), work.with_suffix('.stderr')
    script.write_text('interval:ms:100 /!@ready/ { @ready = 1; printf("profile-ready\\n"); }\n'
                      + probes + 'END { clear(@ready); }\n')
    scope = [] if server is None else ['-p', str(server)]
    with raw.open('xb') as fd, errors.open('xb') as err:
        child = sp.Popen(['bpftrace', '-q', '-B', 'none', '-f', 'json', *scope, script],
                         stdin=sp.DEVNULL, stdout=fd, stderr=err)
    try:
        def ready():
            if child.poll() is not None:
                raise RuntimeError(errors.read_text())
            return 'profile-ready' in raw.read_text()

        fixture.wait_for(ready, errors.read_text)
        yield raw
        child.send_signal(signal.SIGINT)
        assert child.wait(timeout=10) == 0, errors.read_text()
        assert not errors.read_text().strip(), errors.read_text()
    finally:
        if child.poll() is None:
            child.kill()
            child.wait(timeout=10)


def sample(work, server):
    work.with_suffix('.maps').write_text(Path(f'/proc/{server}/maps').read_text())
    return trace(work, server, f'''
profile:hz:{HZ} /pid == {server} && @ready/ {{
    $ip = (uint64)reg("ip");
    if (tid != pid) {{ @other = count(); }}
    else if ($ip >> 63) {{ @kernel[ksym($ip)] = count(); }}
    else {{ @user[usym($ip)] = count(); }}
}}
''')


def merge_symbols(pairs):
    # bpftrace resolves different instruction addresses to the same name;
    # its JSON contains one pair per address, not one per resolved name.
    result = {}
    for key, value in pairs:
        if key in result:
            assert type(value) is int and type(result[key]) is int, key
            value += result[key]
        result[key] = value
    return result


def symbolize_cli(cli, raw, user):
    # This ELF's executable segment has matching virtual and file offsets.
    # Keep unresolved library PCs separate instead of guessing at symbols.
    segments = [line.split() for line in fixture.command('readelf', '-lW', cli).splitlines()
                if line.strip().startswith('LOAD ')]
    executable = [row for row in segments if 'E' in row]
    assert executable and all(int(row[1], 16) == int(row[2], 16) for row in executable)
    ranges = []
    for line in raw.with_suffix('.maps').read_text().splitlines():
        bounds, protection, offset, _, _, *path = line.split(maxsplit=5)
        if path == [str(cli)] and 'x' in protection:
            low, high = map(lambda value: int(value, 16), bounds.split('-'))
            ranges.append((low, high, int(offset, 16)))
    assert ranges, raw
    result, candidates = Counter(), Counter()
    for key, count in user.items():
        pc = int(key, 16) if key.startswith('0x') else None
        for low, high, offset in ranges:
            if pc is not None and low <= pc < high:
                candidates[hex(pc - low + offset)] += count
                break
        else:
            result['unresolved library or mapping' if pc is not None else key] += count
    if candidates:
        output = sp.check_output(['addr2line', '-f', '-C', '-e', cli],
                                 input='\n'.join(candidates) + '\n', text=True, timeout=30).splitlines()
        for name, count in zip(output[::2], candidates.values(), strict=True):
            result['unresolved CLI' if name == '??' else name] += count
    assert result.total() == sum(user.values())
    return result


def trace_maps(raw):
    maps = {}
    for line in raw.read_text().splitlines():
        if not line.strip():
            continue
        event = json.loads(line, object_pairs_hook=merge_symbols)
        if event['type'] == 'map':
            assert not (event['data'].keys() & maps.keys()), event
            maps.update(event['data'])
    return maps


def sampled_counts(cli, raw):
    maps = trace_maps(raw)
    result = {key: maps[key] for key in ('@user', '@kernel')}
    assert min(sum(symbols.values()) for symbols in result.values()) >= 40, raw
    result['@user'] = symbolize_cli(cli, raw, result['@user'])
    return result, maps.get('@other', 0)


def run(cli, work, samples, trials):
    _, packs, args, data = fixture.fixture(cli, work, False)
    for trial in range(trials):
        arms = ('member', 'pack') if trial % 2 == 0 else ('pack', 'member')
        for size in fixture.READ_SIZES:
            rng = random.Random(20261211 + size)
            offsets = [rng.randrange(fixture.SIZE // size) * size for _ in range(samples)]
            warm = range(0, fixture.SIZE, size)
            for arm in arms:
                for profiled in ((False, True) if trial % 2 == 0 else (True, False)):
                    dest = packs if arm == 'pack' else None
                    path = work / f'{trial + 1}-{size}-{arm}-{int(profiled)}'
                    log = path.with_suffix('.log')
                    with fixture.attach(args, log, dest, with_pid=True) as (disk, server):
                        assert Path(f'/proc/{server}/exe').resolve(strict=True) == cli
                        if dest:
                            fixture.wait_for_packs(packs, log)
                        fixture.measure(disk, data, size, (0,), warm_offsets=warm)
                        probe = sample(path, server) if profiled else contextlib.nullcontext()
                        with probe as raw:
                            result = fixture.measure(disk, data, size, offsets, warm_offsets=())
                    if dest:
                        hits = fixture.frame_reads(size, warm) + fixture.frame_reads(size, (0, *offsets))
                        report = log.read_text()
                        assert f'auxiliary pack reads={hits} fallbacks=0 ' in report and ' error=None' in report, report
                        assert not list(packs.iterdir()), report
                    if profiled:
                        counts, other = sampled_counts(cli, raw)
                        result.update(main_user=counts['@user'], main_kernel=counts['@kernel'], other=other)
                    print(json.dumps(dict(result, trial=trial + 1, arm=arm, size=size, profiled=profiled)), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    parser.add_argument('--samples', type=int, default=16384)
    parser.add_argument('--trials', type=int, choices=range(1, 5), default=2)
    opts = parser.parse_args()
    if not 8192 <= opts.samples <= 65536:
        parser.error('choose 8,192 to 65,536 reads per arm')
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
