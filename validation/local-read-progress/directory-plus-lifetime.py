#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read the actual READDIRPLUS and LOOKUP lifetimes for a mounted child."""

import argparse
from collections import Counter
from contextlib import contextmanager, ExitStack
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import stat
import struct
import subprocess as sp
import tempfile
import time

spec = importlib.util.spec_from_file_location('reference', Path(__file__).with_name('directory-reference.py'))
reference = importlib.util.module_from_spec(spec)
spec.loader.exec_module(reference)
workload = reference.workload
CALL = re.compile(r'^read\(\d+[^,]*, "((?:\\x[0-9a-f]{2})+)"')
PAYLOAD = re.compile(r'"((?:\\x[0-9a-f]{2})+)"')
OPCODE = re.compile(r'fuse_request_send: connection \d+ req \d+ opcode \d+ \((FUSE_\w+)\)')
NAMES = {'first': (0o640, 77), 'second': (0o644, 128), 'third': (0o600, 129)}
IN = struct.Struct('=IIQQ')
OUT = struct.Struct('=IiQ')
ENTRY = struct.Struct('=QQQQIIQQ')
ENTRY_BYTES = 128  # Linux fuse_entry_out, including fuse_attr.
DIRENT = struct.Struct('=QqII')


def unhex(value):
    return bytes.fromhex(value.replace('\\x', ''))


@contextmanager
def trace_channel(pool, capture):
    files = capture / 'wire'
    with (capture / 'tracer.log').open('xb') as log:
        tracer = sp.Popen(['strace', '-ff', '-qq', '-xx', '-s', '65536', '-o', files, '-P', '/dev/fuse',
                           '-e', 'trace=read,writev', '-p', str(pool.owner.pid)], stderr=log)
        status = Path(f'/proc/{pool.owner.pid}/status')
        try:
            deadline = time.monotonic() + 5
            while f'TracerPid:\t{tracer.pid}' not in status.read_text().splitlines():
                assert tracer.poll() is None and time.monotonic() < deadline, 'strace did not attach'
                time.sleep(.025)
            yield
        finally:
            if tracer.poll() is None:
                tracer.send_signal(signal.SIGINT)
                try:
                    tracer.wait(timeout=10)
                except sp.TimeoutExpired:
                    tracer.kill()
                    tracer.wait(timeout=10)
                    raise
            assert tracer.returncode in (0, -signal.SIGINT, 128 + signal.SIGINT), tracer.returncode
            assert 'TracerPid:\t0' in status.read_text().splitlines()


def wire_records(files):
    requests, replies = {}, {}
    for path in files:
        for line in path.read_text().splitlines():
            if match := CALL.match(line):
                raw = unhex(match[1])
                if len(raw) >= 40:
                    length, op, unique, _ = IN.unpack_from(raw)
                    assert length == len(raw)
                    assert unique not in requests
                    requests[unique] = op, raw[40:]
            elif line.startswith('writev('):
                raw = b''.join(unhex(value) for value in PAYLOAD.findall(line))
                if len(raw) >= OUT.size:
                    length, error, unique = OUT.unpack_from(raw)
                    assert length == len(raw)
                    if unique and error == 0:
                        assert unique not in replies
                        replies[unique] = raw[OUT.size:]
    return requests, replies


def entry(data):
    node, generation, ent_sec, attr_sec, ent_ns, attr_ns, ino, size = ENTRY.unpack_from(data)
    mode, links = struct.unpack_from('=II', data, 100)
    return dict(inode=node, generation=generation, attr_inode=ino, size=size, mode=mode, links=links,
                entry_ttl_ns=ent_sec * 10**9 + ent_ns, attr_ttl_ns=attr_sec * 10**9 + attr_ns)


def inspect(capture, name, st):
    requests, replies = wire_records(capture.glob('wire.*'))
    from_plus, from_lookup = [], []
    target = os.fsencode(name)
    for unique in requests.keys() & replies.keys():
        op, payload = requests[unique]
        data = replies[unique]
        if op == 1 and payload == target + b'\0':
            from_lookup.append(entry(data))
        elif op == 44:
            offset = 0
            while offset < len(data):
                ino, _, size, _ = DIRENT.unpack_from(data, offset + ENTRY_BYTES)
                start = offset + ENTRY_BYTES + DIRENT.size
                if data[start:start + size] == target:
                    row = entry(data[offset:])
                    assert ino == row['inode']
                    from_plus.append(row)
                offset = (start + size + 7) & ~7
            assert offset == len(data), (offset, len(data))
    assert len(from_plus) == 1, (requests.keys(), replies.keys(), from_plus)
    for row in from_plus + from_lookup:
        assert (row['inode'], row['attr_inode'], row['size'], row['mode'], row['links']) == (
            st.st_ino, st.st_ino, st.st_size, st.st_mode, st.st_nlink), row
    assert len({r['generation'] for r in from_plus + from_lookup}) == 1
    return dict(plus=from_plus[0], lookup=from_lookup)


def traced(instance, fn):
    path, control = instance / 'trace', instance / 'tracing_on'
    path.write_text('')
    control.write_text('1')
    try:
        value = fn()
    finally:
        control.write_text('0')
    raw = path.read_text()
    sizes = re.search(r'entries-in-buffer/entries-written:\s*(\d+)/(\d+)', raw)
    requests = OPCODE.findall(raw)
    assert sizes and int(sizes[1]) == int(sizes[2]) == len(requests), raw[:1024]
    return value, dict(sorted(Counter(requests).items()))


def main(cli, scratch, rounds, retained):
    workload.require_private_runtime()
    workload.configure('one')
    with tempfile.TemporaryDirectory(prefix='plus-lifetime-', dir=scratch) as root, ExitStack() as stack:
        pool = workload.Pool(cli, Path(root) / 'pool', b's')
        stack.callback(pool.close)
        pool.seed()
        pool.mount('populate', '--options', 'noatime')
        reference.seed(pool.mnt, NAMES)
        pool.export()
        instance = stack.enter_context(reference.trace_instance())
        for seq in range(rounds):
            for strict in ((False, True) if seq % 2 == 0 else (True, False)):
                opts = ('--coherency', 'strict') if strict else ()
                pool.mount(f'{seq}-{strict}', '--read-only', '--options', 'noatime', *opts)
                try:
                    fd = os.open(pool.mnt / 'listing', os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
                    try:
                        capture = Path(root) / f'wire-{seq}-{strict}'
                        capture.mkdir()
                        with trace_channel(pool, capture):
                            rows, page = traced(instance, lambda: os.listdir(fd))
                            reference.check(rows, NAMES, False)
                            assert page.get('FUSE_READDIRPLUS') == 1, page
                            stats = []
                            for _ in range(2):
                                st, requests = traced(instance, lambda: os.stat('first', dir_fd=fd, follow_symlinks=False))
                                assert stat.S_ISREG(st.st_mode) and st.st_nlink == 1
                                assert (stat.S_IMODE(st.st_mode), st.st_size) == NAMES['first']
                                stats.append(requests)
                        wire = inspect(capture, 'first', st)
                        if retained and not strict:
                            assert stats == [{}, {}] and not wire['lookup'], (stats, wire)
                            assert wire['plus']['entry_ttl_ns'] == wire['plus']['attr_ttl_ns'] == 5_000_000_000, wire
                        else:
                            assert wire['lookup'] and stats[0].get('FUSE_LOOKUP') == 1, (stats, wire)
                            assert wire['plus']['entry_ttl_ns'] == wire['plus']['attr_ttl_ns'] == 0, wire
                            if strict:
                                assert stats[0] == stats[1], stats
                        print(json.dumps(dict(round=seq, strict=strict, listing=page, stats=stats, **wire)), flush=True)
                    finally:
                        os.close(fd)
                finally:
                    pool.export()

        if retained:
            pool.mount('edit', '--options', 'noatime')
            child = pool.mnt / 'listing' / 'first'
            child.chmod(0o600)
            with child.open('ab') as out:
                out.write(b'changed')
            child.rename(child.with_name('replacement'))
            pool.export()
            pool.mount('reimport', '--read-only', '--options', 'noatime')
            try:
                expected = (NAMES | {'replacement': (0o600, 84)})
                del expected['first']
                path = pool.mnt / 'listing'
                reference.check(reference.listing(path, True), expected, True)
                assert not (path / 'first').exists()
                assert (path / 'replacement').read_bytes() == bytes(77) + b'changed'
            finally:
                pool.export()


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('tidefs', type=Path)
    p.add_argument('scratch', type=Path)
    p.add_argument('--rounds', type=int, choices=range(1, 9), default=4)
    p.add_argument('--retained', action='store_true', help='require fixed buffered plus lifetimes')
    args = p.parse_args()
    assert __debug__ and os.uname().machine == 'x86_64'
    main(args.tidefs.resolve(strict=True), args.scratch.resolve(strict=True), args.rounds, args.retained)
