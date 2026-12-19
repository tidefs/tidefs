#!/usr/bin/env python3
"""Cover both funded inodes through a mounted root directory barrier."""
import argparse
import errno
import importlib
import os
import pathlib
import select
import socket
import subprocess as sp
import time
import tempfile

fixture = importlib.import_module('funded-buffer')
GRAIN = fixture.GRAIN


class CoverCase(fixture.BufferedCase):
    def cut_env(self, idx, stage):
        env = super().cut_env(idx, stage)
        if self.group:
            env['TIDEFS_COMPACT_QA_COVER'] = '1'
        return env


CLIENT = r'''
import os, sys
root = sys.argv[1]
try:
    fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    os.fsync(fd)
    print('covered', flush=True)
except OSError as e:
    print(e.errno, file=sys.stderr, flush=True)
    sys.exit(1)
'''


def run(case, scenario):
    case.lane('read')
    tail = case.path / 'held-tail' if scenario == 'tail' else None
    if tail is not None:
        tail.mkdir()
    case.lane('write', held_pool=0, prepaid=True, hold_tail=tail)
    stage = 'one-normal' if scenario == 'one-normal' else 'before-witness'
    owner = case.mount(0, cut=stage, generation=4, separate=not case.group, prepaid=True)
    peer = case.mount(1, separate=True, prepaid=True)
    old = case.choices(0)
    head = case.head(0)
    writers = [case.client(0, name, text) for name, text in [('alpha', 'Xx'), ('beta', 'Z')]]
    for writer in writers:
        fixture.line(writer, b'write\n')
    peer_writer = (case.client(1, 'alpha', 'Pp', mode='start')
                   if scenario != 'disabled' else None)
    (case.path / 'arm').touch()
    root = case.child(CLIENT, case.targets[0])
    if tail is not None:
        fixture.until((tail / 'started').exists, 'missing tail placement gate')
        fixture.until(lambda: case.physical(0, 4) == b'x' * GRAIN, 'missing head placement')
        deadline = time.monotonic() + 0.25
        while time.monotonic() < deadline:
            assert root.poll() is None and not (case.path / 'cut-ready').exists()
            assert case.choices(0) == old
            time.sleep(0.01)
        (tail / 'release').touch()
    if scenario == 'disabled':
        fixture.exact(root, b'covered\n')  # Linux treats FSYNCDIR ENOSYS as success.
        assert case.choices(0) == old and not (case.path / 'cut-ready').exists()
        case.kill(0, owner)
        expected = ('AB', 'C')
    else:
        fixture.until(lambda: root.poll() is not None or (case.path / 'cut-ready').exists(),
                      'missing covering publication')
        assert root.poll() is None, (root.stdout.read(), root.stderr.read())
        assert not select.select([root.stdout], [], [], 0.1)[0], 'premature root reply'
        case.grain(0, 3, ord('X'))
        case.grain(0, 4, ord('x'))
        case.grain(0, 5, ord('Z'))
        assert scenario == 'one-normal' or case.choices(0) == old
        assert any(row.startswith('D ') for row in (case.path / 'wire-0').read_text().splitlines())
        fixture.instruct(peer_writer, b'write')
        fixture.exact(peer_writer, b'write\nsync\nclose\n')
        if scenario in ('before-witness', 'one-normal'):
            case.kill(0, owner)
            assert root.wait(timeout=4) != 0 and not root.stdout.read()
            expected = ('AB', 'C') if scenario == 'before-witness' else ('Xx', 'Z')
        else:
            if scenario == 'eio':
                (case.path / 'cut-fail').touch()
            (case.path / 'cut-release').touch()
            if scenario == 'eio':
                fixture.fails(root, errno.EIO)
                assert case.choices(0)[:2] == old[:2]
                expected = ('AB', 'C')
            else:
                fixture.exact(root, b'covered\n')
                advanced = case.head(0)
                assert advanced[0] == head[0] + 1, (head, advanced)
                assert advanced[3] == head[3] + 5, (head, advanced)
                expected = ('Xx', 'Z')
            # Exact crash recovery without either write handle being closed.
            assert all(writer.poll() is None for writer in writers)
            case.kill(0, owner)
    cold = case.mount(0, writable=False)
    fixture.matches(case, 0, *expected)
    for i, original in enumerate(b"ABC"):
        case.grain(0, i, original)
    case.stop(0, cold)
    case.stop(1, peer)
    print(f'PASS {scenario} exact cold {expected}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--disposable-host', required=True)
    parser.add_argument('--bin-dir', type=pathlib.Path, required=True)
    parser.add_argument('scenarios', nargs='+', choices=('disabled', 'before-witness', 'one-normal', 'eio', 'ack', 'tail'))
    args = parser.parse_args()
    assert os.geteuid() == 0 and socket.gethostname() == args.disposable_host
    with tempfile.TemporaryDirectory(prefix='compact-cover-') as name:
        home = pathlib.Path(name)
        shim, wire = home / 'cut.so', home / 'wire.so'
        for source, output in [('cut.c', shim), ('write-flags.c', wire)]:
            sp.run(['cc', '-std=gnu11', '-Wall', '-Wextra', '-Werror', '-shared', '-fPIC',
                    '-o', output, source, '-ldl'], check=True, timeout=15)
        for scenario in args.scenarios:
            scratch = home / scenario
            scratch.mkdir()
            case = CoverCase(scratch, args.bin_dir.resolve(), shim, wire, pair=True, overlap=True,
                             group=scenario != 'disabled', write_trace=True)
            try:
                run(case, scenario)
            except BaseException:
                print((scratch / 'children.log').read_text(errors='replace'), flush=True)
                raise
            finally:
                case.close()


if __name__ == '__main__':
    main()
