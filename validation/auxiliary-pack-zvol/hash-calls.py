# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Count complete BLAKE3 inputs during exact append-only ublk reads."""
import argparse
import importlib.util
import json
import os
from pathlib import Path

spec = importlib.util.spec_from_file_location('server_profile', Path(__file__).with_name('profile.py'))
profile = importlib.util.module_from_spec(spec)
spec.loader.exec_module(profile)
fixture = profile.fixture


def address(cli, symbol):
    found = [line.split()[0] for line in fixture.command('nm', '-C', '--defined-only', cli).splitlines()
             if line.endswith(' ' + symbol)]
    [value] = found
    return hex(int(value, 16))


def magic(text):
    assert len(text) == 8
    return hex(int.from_bytes(text, 'little'))


def probes(cli, server):
    # The unstripped x86-64 ELF passes an indirect result in rdi, followed
    # by the input slice pointer and length. Count unknown inputs rather
    # than attributing them by a fallback rule.
    hash_at = address(cli, 'blake3::hash')
    stream_at = address(cli, 'blake3::Hasher::finalize')
    main = f'/pid == {server} && tid == pid && @ready/'
    return f'''
uprobe:{cli}:{hash_at} {main} {{
    if (arg2 >= 8) {{
        $tag = *(uint64 *)uptr(arg1);
        if (arg2 == 65 && $tag == {magic(b'TideFS s')}) {{ @hash["topology"] = count(); }}
        else if (arg2 == 4064 && $tag == {magic(b'TIDEROOT')}) {{ @hash["root_sector"] = count(); }}
        else if (arg2 == 4096 && $tag == {magic(b'TIDEPK01')}) {{ @hash["pack_header"] = count(); }}
        else if (arg2 == 4096 && $tag == {magic(bytes.fromhex('5449444546524d00'))}) {{
            $object = *(uint64 *)uptr(arg1 + 16);
            $kind = *(uint16 *)uptr(arg1 + 10);
            $role = *(uint8 *)uptr(arg1 + 31);
            $end = *(uint64 *)uptr(arg1 + 24);
            if ($kind == 2 && $object == {magic(b'TIDE:POO')} && $role == 1) {{ @hash["catalog"] = count(); }}
            else if ($kind == 2 && $object == {magic(b'TIDE:VOL')} && $end == {magic(b':MAP:v1' + bytes(1))}) {{ @hash["volume_map"] = count(); }}
            else if ($kind == 2 && $object == {magic(b'TIDE:VOL')} && $end == {magic(b':IDX:v1' + bytes(1))}) {{ @hash["volume_index"] = count(); }}
            else if ($kind == 1 && $object == {magic(b'TIDE:VOL')} && $end == {magic(b':RAW:v1' + bytes(1))}) {{ @hash["volume_data"] = count(); }}
            else {{ @other_frame[$kind, $object, $end] = count(); }}
        }} else {{ @other_hash[arg2, $tag] = count(); }}
    }} else {{ @short_hash[arg2] = count(); }}
}}
uprobe:{cli}:{stream_at} {main} {{ @stream_finalize = count(); }}
'''


def run(cli, work):
    _, packs, args, data = fixture.fixture(cli, work, False)
    for arm in ('member', 'pack'):
        dest = packs if arm == 'pack' else None
        log = work / f'{arm}.log'
        hits = 0
        with fixture.attach(args, log, dest, with_pid=True) as (disk, server):
            assert Path(f'/proc/{server}/exe').resolve(strict=True) == cli
            if dest:
                fixture.wait_for_packs(packs, log)
            for size in fixture.READ_SIZES:
                warm = range(0, fixture.SIZE, size)
                hits += fixture.frame_reads(size, warm) + fixture.frame_reads(size, (0,))
                fixture.measure(disk, data, size, (0,), warm_offsets=warm)
                for offset in range(0, 3 * size, size):
                    offsets = (offset,) * 16
                    frames = fixture.frame_reads(size, offsets)
                    hits += frames
                    with profile.trace(work / f'{arm}-{size}-{offset}', server, probes(cli, server)) as raw:
                        result = fixture.measure(disk, data, size, offsets, warm_offsets=())
                    maps = profile.trace_maps(raw)
                    assert not any(value for key, value in maps.items() if key != '@hash'), maps
                    hashes = maps['@hash']
                    assert hashes['volume_data'] == frames, hashes
                    assert bool(hashes.get('pack_header')) == bool(dest), hashes
                    assert hashes['root_sector'] == hashes['topology'] == 4 * len(offsets), hashes
                    assert hashes['catalog'] == len(offsets), hashes
                    for key in ('volume_index', 'volume_map'):
                        assert hashes[key] >= len(offsets) and hashes[key] % len(offsets) == 0, hashes
                    print(json.dumps(dict(arm=arm, size=size, offset=offset, exact=result['exact'],
                                          calls=hashes), sort_keys=True), flush=True)
        if dest:
            report = log.read_text()
            assert f'auxiliary pack reads={hits} fallbacks=0 ' in report and ' error=None' in report, report
            assert not list(packs.iterdir()), report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('sha')
    parser.add_argument('scratch', type=Path)
    opts = parser.parse_args()
    cli = opts.cli.resolve(strict=True)
    work = opts.scratch.resolve()
    assert os.environ.get('TIDEFS_TEST_ISOLATED_UBLK') == '1' and os.geteuid() == 0
    assert os.uname().machine == 'x86_64'
    assert os.readlink('/proc/self/ns/mnt') != os.readlink('/proc/1/ns/mnt')
    assert not fixture.ublk_present()
    assert fixture.command('sha256sum', cli).split()[0] == opts.sha
    work.mkdir(mode=0o700)
    print(opts.sha, fixture.command('uname', '-r'), fixture.command('bpftrace', '--version'), flush=True)
    run(cli, work)
    assert not fixture.ublk_present()


if __name__ == '__main__':
    main()
