#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check a live shared mapping after a hole punch through a hard link."""

import argparse
from contextlib import ExitStack
import json
import mmap
import os
from pathlib import Path
import tempfile

from alias_punch import OFFSET, PAGE, WIDTH, check, punch, read, sample, scan, verify_links
from concurrent_warm import tide_mount
from mapped_read_advice import reads
from warm_timing import capture, tracer


def mapped_page(mapping, trace, expected):
    with capture(trace):
        page = mapping[OFFSET:OFFSET + PAGE]
    assert page == expected[OFFSET:OFFSET + PAGE], (page[:32].hex(), expected[OFFSET:OFFSET + 32].hex())
    return reads((trace / 'trace').read_text())


def run(cli, scratch):
    scan.require_private_runtime()
    scan.configure('one')
    body, neighbor = scan.data(31), scan.data(32)
    assert body[OFFSET:OFFSET + PAGE] != bytes(PAGE)
    expected = body[:OFFSET] + bytes(PAGE) + body[OFFSET + PAGE:]
    with tempfile.TemporaryDirectory(prefix='mapped-alias-punch-', dir=scratch) as root:
        pool = scan.Pool(cli, Path(root) / 'pool', b's')
        try:
            pool.seed()
            with tide_mount(pool, 'seed-files') as mounted:
                for name, payload in [('original', body), ('neighbor', neighbor)]:
                    with (mounted / name).open('xb', buffering=0) as writer:
                        assert writer.write(payload) == WIDTH
                        os.fsync(writer.fileno())
                os.link(mounted / 'original', mounted / 'alias')
            with tide_mount(pool, 'mapped-writable') as mounted, ExitStack() as stack:
                assert not os.statvfs(mounted).f_flag & os.ST_RDONLY
                reader = stack.enter_context((mounted / 'original').open('rb', buffering=0)).fileno()
                writer = stack.enter_context((mounted / 'alias').open('r+b', buffering=0)).fileno()
                other = stack.enter_context((mounted / 'neighbor').open('rb', buffering=0)).fileno()
                verify_links(reader, writer, WIDTH)
                before = sample(pool)
                assert before[1] == 0
                read(reader, body)
                read(other, neighbor)
                warm = check(pool, 'warm both inodes', before, fills=2)
                assert warm[1] >= 2 * WIDTH

                mapping = stack.enter_context(mmap.mmap(reader, WIDTH, flags=mmap.MAP_SHARED,
                                                        prot=mmap.PROT_READ))
                trace = stack.enter_context(tracer(False))
                assert mapping[:] == body
                assert not mapped_page(mapping, trace, body), 'not a Linux page hit before punch'
                # No target read, advice, remap, close, or sync between the
                # mutation and the mapped page load that checks its result.
                punch(writer)
                punched = check(pool, 'invalidate one owner copy', warm, invalidations=1)
                assert warm[1] - punched[1] == WIDTH
                changed = mapped_page(mapping, trace, expected)
                assert changed, 'expected a FUSE refault after punch'
                assert not mapped_page(mapping, trace, expected), 'refault did not warm Linux pages'
                print(json.dumps(dict(phase='mapped after punch', fuse_reply_sizes=dict(changed))), flush=True)
                assert mapping[:] == expected
                verify_links(reader, writer, WIDTH)
                after_mapping = sample(pool)
                read(other, neighbor)
                check(pool, 'unrelated inode still hits', after_mapping, hits=1)
                os.fsync(writer)
            with tide_mount(pool, 'verify', '--read-only') as mounted:
                with (mounted / 'original').open('rb') as a, (mounted / 'alias').open('rb') as b:
                    verify_links(a.fileno(), b.fileno(), WIDTH)
                    assert a.read() == b.read() == expected
                assert (mounted / 'neighbor').read_bytes() == neighbor
        finally:
            pool.close()
    print(json.dumps(dict(verified_paths=3)), flush=True)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ('tidefs', 'scratch'):
        parser.add_argument(arg, type=Path)
    args = parser.parse_args()
    assert __debug__ and os.sysconf('SC_PAGE_SIZE') == PAGE
    run(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True))
