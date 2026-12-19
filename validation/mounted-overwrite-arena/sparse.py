#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare selected allocation shape through the disposable Linux FUSE carrier."""

import argparse
import json
import os
import pathlib
import signal
import statistics
import subprocess
import tempfile
import time

from run import ARENA, COPIES, DATA, FRAME, GRAIN, KEY, overwrite, pread, replace_byte, until, word


def physical_rows(member, magic, grains):
    a, b, w = [pread(member, offset, FRAME) for offset in COPIES]
    assert a == b == w
    root = pread(member, ARENA + word(a, 48) * FRAME, FRAME)
    assert root[64:72] == magic and word(root, 120) == grains
    offset = ARENA + word(root, 64 + 160 + 2 * 64) * FRAME
    pages = set()
    rows = {}

    def visit(at):
        assert at not in pages
        pages.add(at)
        page = pread(member, at, FRAME)
        assert page[64:68] == bytes((1, 0, 2, 0))
        level = int.from_bytes(page[68:70], 'little')
        count = int.from_bytes(page[70:72], 'little')
        assert 0 <= level <= 3 and 0 <= count <= 32
        if level:
            for i in range(128, 128 + 120 * count, 120):
                visit(ARENA + word(page, i + 64) * FRAME)
        else:
            for i in range(128, 128 + 48 * count, 48):
                grain = word(page, i)
                assert grain not in rows
                rows[grain] = word(page, i + 8)

    visit(offset)
    return rows, len(pages), offset, (a, b, w)



def timed_writes(path):
    def counters():
        return [int(c) for c in pathlib.Path('/proc/stat').read_text().splitlines()[0].split()[1:9]]

    samples = []
    before = counters()
    start = time.monotonic_ns()
    for n in range(256):
        then = time.monotonic_ns()
        overwrite(path, n)
        samples.append(time.monotonic_ns() - then)
    elapsed = time.monotonic_ns() - start
    ticks = [b - a for a, b in zip(before, counters(), strict=True)]
    return dict(mib_s=32e9 / elapsed, p95_ms=sorted(samples)[243] / 1e6,
                p50_ms=statistics.median(samples) / 1e6, steal=ticks[7] / sum(ticks))


def run(binaries, scratch, name, magic, grains, foreign, timed=False, census=False):
    target, sockets, locks = (scratch / n for n in ('mount', 'sock', 'locks'))
    for path in (target, sockets, locks):
        path.mkdir(mode=0o700)
    ids = tuple(f'{n:02x}' * 16 for n in (112, 113, 114))
    member = scratch / 'member'
    subprocess.run([binaries / 'tidefs-arena-seed', member, name, *ids, str(grains)],
                   input=KEY, check=True, timeout=10)
    initial, initial_pages, _, _ = physical_rows(member, magic, grains)
    expected_rows = {0: 1, 1: 1}
    if magic == b'TIDAROT2':
        expected_rows.update((g, 0) for g in range(2, grains))
    assert initial == expected_rows, initial
    expected_size = member.stat().st_size
    assert member.stat().st_blocks * 512 < 4 << 20
    children = []

    def mount(path=None, refusal=None):
        binary = (path or binaries) / 'tidefs-arena-mount'
        owner = subprocess.Popen([f'tidefsd {name}', member, target, locks, sockets, name, *ids],
                                 executable=binary, stdin=subprocess.PIPE, stderr=subprocess.PIPE)
        children.append(owner)
        owner.stdin.write(KEY)
        owner.stdin.close()
        if refusal:
            assert owner.wait(timeout=10) != 0 and refusal in owner.stderr.read()
            assert not os.path.ismount(target)
        else:
            until(lambda: os.path.ismount(target) or owner.poll() is not None, 'arena mount')
            assert owner.poll() is None, owner.stderr.read()
        return owner

    def check_bytes(a, b):
        assert pread(target / 'alpha', 0, GRAIN) == bytes([a]) * GRAIN
        assert pread(target / 'beta', 0, GRAIN) == bytes([b]) * GRAIN
        assert pread(member, DATA, GRAIN) == b'A' * GRAIN
        assert pread(member, DATA + GRAIN, GRAIN) == b'B' * GRAIN

    try:
        for lane in ('read', 'write'):
            children.append(subprocess.Popen([binaries / 'tidefs-arena-host', lane, sockets, locks, '2', '1']))
            until((sockets / f'arena-{lane}.sock').is_socket, f'{lane} endpoint')
        owner = mount()
        check_bytes(0x41, 0x42)
        if timed:
            timing = timed_writes(target / 'alpha')
            owner.kill()
            assert owner.wait(timeout=10) == -signal.SIGKILL
            subprocess.run(['umount', '-l', target], check=True, timeout=10)
            owner = mount()
            check_bytes(255, 0x42)
            subprocess.run(['umount', target], check=True, timeout=10)
            assert owner.wait(timeout=10) == 0
            assert member.stat().st_size == expected_size
            print(json.dumps(dict(arm=name, writes=256, cold_exact=True, **timing)), flush=True)
            return
        stages = []

        def visit_turn(turn):
            if not census:
                return
            rows, pages, _, (choice, _, _) = physical_rows(member, magic, grains)
            stages.append((turn, rows, pages, word(choice, 40), word(choice, 56), word(choice, 64)))

        overwrite(target / 'alpha', 0x73)
        visit_turn(1)
        overwrite(target / 'beta', 0x8a)
        visit_turn(2)
        check_bytes(0x73, 0x8a)
        rows, selected_pages, _, _ = physical_rows(member, magic, grains)
        assert {k: v for k, v in rows.items() if v} == {0: 2, 1: 2, 2: 1, 3: 1}, rows
        assert initial_pages == selected_pages == 1
        expected_a, expected_b = 0x73, 0x8a
        wide_rows, wide_pages = 0, 0
        if grains > 32:
            for n in range(144):
                expected_a = (n + 11) % 256
                overwrite(target / 'alpha', expected_a)
                visit_turn(n + 3)
                if n == 31:
                    r, pages, _, _ = physical_rows(member, magic, grains)
                    assert len(r) == 36 and pages > 1, (len(r), pages)
            r, wide_pages, _, _ = physical_rows(member, magic, grains)
            wide_rows = len(r)
            assert wide_rows == 128 and wide_pages > 1, (wide_rows, wide_pages)
            assert {k: v for k, v in r.items() if k < 2} == {0: 2, 1: 2}
            assert sum(v == 1 for v in r.values()) == 2
        owner.kill()
        assert owner.wait(timeout=10) == -signal.SIGKILL
        subprocess.run(['umount', '-l', target], check=True, timeout=10)
        owner = mount()
        check_bytes(expected_a, expected_b)
        subprocess.run(['umount', target], check=True, timeout=10)
        assert owner.wait(timeout=10) == 0
        _, _, offset, choices = physical_rows(member, magic, grains)
        if foreign:
            mount(foreign, b'root')
            assert tuple(pread(member, p, FRAME) for p in COPIES) == choices
        previous = replace_byte(member, offset)
        mount(refusal=b'verify selected overwrite arena metadata')
        assert tuple(pread(member, p, FRAME) for p in COPIES) == choices
        replace_byte(member, offset, previous)
        owner = mount()
        check_bytes(expected_a, expected_b)
        subprocess.run(['umount', target], check=True, timeout=10)
        assert owner.wait(timeout=10) == 0
        assert member.stat().st_size == expected_size
        print(json.dumps(dict(arm=name, grains=grains, initial_pages=initial_pages, initial_rows=len(initial),
                              selected_pages_after_two=selected_pages, selected_rows_after_two=len(rows),
                              wide_rows=wide_rows, wide_pages=wide_pages, member_bytes=expected_size,
                              backing_bytes=member.stat().st_blocks * 512,
                              cold_exact=True, damage_refused=True, foreign_refused=bool(foreign))), flush=True)
        return stages
    finally:
        if os.path.ismount(target):
            subprocess.run(['umount', '-l', target], check=True, timeout=10)
        for child in reversed(children):
            if child.poll() is None:
                child.kill()
            child.wait(timeout=10)


def qualify_physical_leaf(work, timed):
    orders = (('baseline', 'candidate'), ('candidate', 'baseline'),
              ('baseline', 'baseline'), ('candidate', 'candidate'),
              ('candidate', 'baseline'), ('baseline', 'candidate'))
    if timed:
        for pair, arms in enumerate(orders):
            for run_index, arm in enumerate(arms):
                with tempfile.TemporaryDirectory(prefix='leaf-timed-', dir=work) as directory:
                    run(work / arm, pathlib.Path(directory), f'arena-qa-{arm}-{pair}-{run_index}',
                        b'TIDAROT3', 32, None, timed=True)
        return
    samples = {}
    for arm in ('baseline', 'candidate'):
        with tempfile.TemporaryDirectory(prefix='leaf-wide-', dir=work) as directory:
            samples[arm] = run(work / arm, pathlib.Path(directory), f'arena-qa-{arm}-leaf',
                               b'TIDAROT3', 262144, None, census=True)
    stock, direct = samples['baseline'], samples['candidate']
    assert len(stock) == len(direct) == 146
    for a, b in zip(stock, direct):
        turn, _, pages, _, _, sequence = a
        assert a[:-1] == b[:-1], (a, b)
        saving = sequence - b[-1]
        # The input leaf remains the root through the first split. Later
        # turns start at an interior root and execute the original edits.
        assert saving == int(turn <= 31), (a, b)
        assert (pages == 1) == (turn < 31), (a, b)
    print(json.dumps(dict(physical_leaf_turns=30, split_turn=31, interior_turns=115,
                          avoided_intermediate_encodes=31, cold_exact=True)), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('work', type=pathlib.Path)
    parser.add_argument('--disposable-host', required=True)
    parser.add_argument('--timed', action='store_true')
    parser.add_argument('--physical-leaf', action='store_true')
    args = parser.parse_args()
    if os.geteuid() != 0 or os.uname().nodename != args.disposable_host:
        parser.error('requires root on the named disposable host')
    work = args.work.resolve(strict=True)
    prefix = 'tf-arena-leaf.' if args.physical_leaf else 'tf-arena-sparse.'
    if args.disposable_host != 'snajpaqa151' or work.parent != pathlib.Path('/tmp') or not work.name.startswith(prefix):
        parser.error('requires the private VM151 test directory')
    if args.physical_leaf:
        qualify_physical_leaf(work, args.timed)
        return
    if args.timed:
        orders = (('baseline', 'candidate'), ('candidate', 'baseline'),
                  ('baseline', 'baseline'), ('candidate', 'candidate'),
                  ('candidate', 'baseline'), ('baseline', 'candidate'))
        for pair, arms in enumerate(orders):
            for run_index, arm in enumerate(arms):
                magic = b'TIDAROT2' if arm == 'baseline' else b'TIDAROT3'
                with tempfile.TemporaryDirectory(prefix='timed-', dir=work) as directory:
                    run(work / arm, pathlib.Path(directory), f'arena-qa-{arm}-{pair}-{run_index}',
                        magic, 32, None, timed=True)
        return
    for arm, magic, grains, other in [('baseline', b'TIDAROT2', 32, 'candidate'),
                                      ('candidate', b'TIDAROT3', 32, 'baseline'),
                                      ('candidate', b'TIDAROT3', 262144, None)]:
        with tempfile.TemporaryDirectory(prefix='case-', dir=work) as directory:
            run(work / arm, pathlib.Path(directory), f'arena-qa-{arm}-{grains}', magic, grains,
                work / other if other else None)


if __name__ == '__main__':
    main()
