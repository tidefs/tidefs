#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Compare selected allocation shape through the disposable Linux FUSE carrier."""

import argparse
import json
import os
import pathlib
import signal
import subprocess
import tempfile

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



def run(binaries, scratch, name, magic, grains, foreign):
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
        overwrite(target / 'alpha', 0x73)
        overwrite(target / 'beta', 0x8a)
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
    finally:
        if os.path.ismount(target):
            subprocess.run(['umount', '-l', target], check=True, timeout=10)
        for child in reversed(children):
            if child.poll() is None:
                child.kill()
            child.wait(timeout=10)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('work', type=pathlib.Path)
    parser.add_argument('--disposable-host', required=True)
    args = parser.parse_args()
    if os.geteuid() != 0 or os.uname().nodename != args.disposable_host:
        parser.error('requires root on the named disposable host')
    work = args.work.resolve(strict=True)
    if args.disposable_host != 'snajpaqa151' or work.parent != pathlib.Path('/tmp') or not work.name.startswith('tf-arena-sparse.'):
        parser.error('requires the private VM151 test directory')
    for arm, magic, grains, other in [('baseline', b'TIDAROT2', 32, 'candidate'),
                                      ('candidate', b'TIDAROT3', 32, 'baseline'),
                                      ('candidate', b'TIDAROT3', 262144, None)]:
        with tempfile.TemporaryDirectory(prefix='case-', dir=work) as directory:
            run(work / arm, pathlib.Path(directory), f'arena-qa-{arm}-{grains}', magic, grains,
                work / other if other else None)


if __name__ == '__main__':
    main()
