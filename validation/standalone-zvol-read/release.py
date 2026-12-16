# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise a deferred volume destroy without closing the standalone ublk writer."""
import argparse
import errno
import json
import mmap
import os
from pathlib import Path
import random
import subprocess as sp

import shared

block = shared.block
command = shared.command
GRAIN = 64 << 10
CAPACITY = 28 << 20
VOLUME = 16 << 20


def status(cli, pool):
    reply = sp.run([cli, 'pool', 'status', pool, '--json'], text=True, capture_output=True, timeout=5)
    state = json.loads(reply.stdout)
    if reply.returncode == 1 and state.get('kind') == 'owner_busy' and state.get('retryable') is True:
        return None
    reply.check_returncode()
    return state


def run(cli, work, retain):
    pool = 'cursor'
    shared.fixture.MEMBER = CAPACITY
    on_disk = work / 'member.img'
    rng = random.Random(104)
    victim = rng.randbytes(15 << 20)
    refill = rng.randbytes(VOLUME)
    expected = bytearray(VOLUME)
    existing = tuple(Path('/dev', name) for name in sorted(block.ublk_devices()))
    with shared.fixture.loop_device(on_disk) as member:
        devices = ('--devices', member)
        command(cli, 'pool', 'create', pool, '--no-mount', *devices)
        command(cli, 'volume', 'create', pool + '/victim', '--size', str(VOLUME), *devices)
        command(cli, 'volume', 'create', pool + '/read', '--size', str(VOLUME), *devices)
        with block.attach([cli, 'block', 'attach', pool + '/victim', *devices], work / 'victim.log',
                          existing=existing) as disk:
            with block.direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, GRAIN) as page:
                for at in range(0, len(victim), GRAIN):
                    page[:] = victim[at:at + GRAIN]
                    assert os.pwritev(fd, [page], at) == GRAIN
                    os.fsync(fd)
        with block.attach([cli, 'block', 'attach', pool + '/read', *devices], work / 'live.log',
                          existing=existing) as disk, \
             block.direct(disk, os.O_RDWR) as fd, mmap.mmap(-1, GRAIN) as page:
            seq = Path('/sys/class/block', disk.name, 'diskseq')
            original = seq.read_text()
            page[:] = rng.randbytes(GRAIN)
            expected[:GRAIN] = page[:]
            assert os.pwritev(fd, [page], 0) == GRAIN
            if not retain:
                released = json.loads(command(cli, 'volume', 'destroy', pool + '/victim', '--json'))['reclaim']
                print('destroy', released, flush=True)
                assert released['pending_objects'] > 16 and released['handed_off_objects'] == 0
                assert released['pending_plans'] > 0 and not released.get('handoff_error')
                held = block.wait_for(lambda: status(cli, pool), lambda: 'no status while claim held')['volume_reclaim']
                assert held['pending_objects'] == released['pending_objects']
            os.fsync(fd)
            if not retain:
                last = None

                def drained():
                    nonlocal last
                    state = status(cli, pool)
                    if state:
                        last = state['volume_reclaim']
                    return last == {'pending_plans': 0, 'pending_objects': 0}

                # Exit the attach context normally even when the stock drain stalls.
                try:
                    block.wait_for(drained, lambda: f'pending cursor after flush on same attachment: {last}')
                except RuntimeError as err:
                    drain_error = err
                else:
                    drain_error = None
            else:
                drain_error = None
            if drain_error is None:
                assert seq.read_text() == original
                accepted = GRAIN
                for at in range(GRAIN, VOLUME, GRAIN):
                    page[:] = refill[at:at + GRAIN]
                    try:
                        assert os.pwritev(fd, [page], at) == GRAIN
                    except OSError as err:
                        if not retain or err.errno != errno.ENOSPC:
                            raise
                        break
                    os.fsync(fd)
                    expected[at:at + GRAIN] = page[:]
                    accepted += GRAIN
                assert seq.read_text() == original
                print('live-fsynced', accepted, 'diskseq', original.strip(), flush=True)
        if drain_error is not None:
            raise drain_error
        if retain:
            assert accepted < VOLUME, "retained victim did not limit capacity"
        else:
            assert accepted == VOLUME, accepted
        with block.attach([cli, 'block', 'attach', pool + '/read', *devices], work / 'cold.log',
                          existing=existing) as disk, \
             block.direct(disk, os.O_RDONLY) as fd, mmap.mmap(-1, GRAIN) as page:
            for at in range(0, VOLUME, GRAIN):
                assert os.preadv(fd, [page], at) == GRAIN
                assert page[:] == expected[at:at + GRAIN], at
            assert status(cli, pool)['volume_reclaim'] == {'pending_plans': 0, 'pending_objects': 0}
            print('cold-volume-exact', VOLUME, flush=True)
    on_disk.unlink()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cli', type=Path)
    parser.add_argument('work', type=Path, help='new scratch directory for the disposable member')
    parser.add_argument('--retain', action='store_true', help='leave the victim selected as a capacity control')
    args = parser.parse_args()
    args.work.mkdir(mode=0o700)
    run(args.cli.resolve(), args.work.resolve(), args.retain)
