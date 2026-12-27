# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run only through the private mount and PID namespace in run.py."""
import errno
import hashlib
import os
import time


GRAIN = 128 << 10


def contents(name, size):
    return hashlib.shake_256(name.encode()).digest(size)


def exercise(trial, require):
    mount = trial.mounts['a']
    files = {}
    stamps = {}

    def verify(tag):
        require(set(os.listdir(mount)) == files.keys(), f'{tag}: wrong names')
        for name, length in files.items():
            path = mount / name
            require(path.read_bytes() == contents(name, length), f'{tag}: wrong contents: {name}')
            if name in stamps:
                require(path.stat().st_mtime_ns == stamps[name], f'{tag}: wrong mtime: {name}')
        trial.record('verified', phase=tag, files=len(files), accepted=sum(files.values()))

    def publish():
        fd = os.open(mount, os.O_DIRECTORY | os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def refused(op, name, error):
        if error.errno != errno.ENOSPC:
            raise error
        trial.record('refused', op=op, name=name)
        return False

    def add(name, length, stamp=False):
        start = time.monotonic_ns()
        try:
            fd = os.open(mount / name, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o644)
        except OSError as error:
            return refused('create', name, error)
        files[name] = 0
        complete = True
        try:
            elapsed = time.monotonic_ns() - start
            data = contents(name, length)
            while files[name] < length:
                pos = files[name]
                try:
                    count = os.pwrite(fd, data[pos:pos + GRAIN], pos)
                except OSError as error:
                    complete = refused('write', name, error)
                    break
                require(0 < count <= min(GRAIN, length - pos), f'invalid accepted count: {name}')
                files[name] += count
            if stamp:
                when = 1660000000000000000 + len(files) * 100000
                try:
                    os.utime(fd, ns=(when, when))
                except OSError as error:
                    complete = refused('utime', name, error)
                else:
                    stamps[name] = when
            # Even a partial file must be syncable. ENOSPC is never allowed
            # here, at close, or at the directory barrier for accepted edits.
            if length:
                os.fdatasync(fd)
            trial.record('accepted', name=name, length=files[name], create_ns=elapsed)
        finally:
            os.close(fd)
        return complete

    require(add('protected', GRAIN, True), 'could not seed survivor')
    publish()
    trial.export_reclaim()
    trial.start_peer(False)
    trial.mount('a', 'load')
    verify('seed')
    continuous = trial.case == 'reclaim-live'
    fills = 8 if continuous else 3
    for cycle in range(fills):
        if cycle:
            for name in sorted(files.keys() - {'protected'}):
                (mount / name).unlink()
                del files[name]
                stamps.pop(name, None)
            publish()
        # No idle wait, inspection, extra sync or remount after publication.
        for i in range(65):
            if not add(f'b{cycle}-{i:05d}', 8 * GRAIN):
                break
        else:
            raise RuntimeError('no refusal within member capacity')
        publish()
        verify(f'fill-{cycle}')
        accepted = sum(files.values()) - GRAIN
        trial.record('fill', cycle=cycle, accepted=accepted)
        if accepted < 32 << 20:
            # Keep the failed image as-is. Finish the recovery check for
            # the accepted prefix instead of deleting it in the next cycle.
            return verify, f'early refusal in cycle {cycle}: {accepted} new bytes'
        for i in range(64):
            if not add(f't{cycle}-{i:05d}', 0, True):
                break
        publish()
        verify(f'full-{cycle}')
        if not continuous or cycle + 1 == fills:
            trial.export_reclaim()
            trial.start_peer(False)
            trial.mount('a', f'reopen-{cycle}')
            verify(f'recovered-{cycle}')
    return verify, None
