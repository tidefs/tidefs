# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One exclusive, stable image per voter. No user-supplied block-device paths."""
import os
from pathlib import Path


def private_disk(images, out, slot, reopening, prefix, size_mib):
    if reopening != (slot in images):
        raise ValueError('only initial boot may create an image')
    path = Path(out) / f'{prefix}{slot}.tidefs-test.raw'
    if not reopening:
        with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR, 0o600), 'wb') as f:
            f.write(f'TideFS/new-disk/1/{slot}'.encode())
            f.truncate(size_mib * 1024 * 1024)
            f.flush()
            os.fsync(f.fileno())
            st = os.fstat(f.fileno())
            images[slot] = st.st_dev, st.st_ino
    st = path.lstat()
    if (st.st_dev, st.st_ino) != images[slot]:
        raise RuntimeError('guest image replaced')
    return path


class Restart:
    def __init__(self):
        self.phase = 0
        self.first = None
        self.images = {}
        self.boots = {}

    def disk(self, out, slot, reopening):
        if slot not in (1, 2, 3):
            raise ValueError('not a voter slot')
        return private_disk(self.images, out, slot, reopening, 'voter', 256)

    def change(self, action, slot, stop, start):
        if self.phase >= 3 or action != ('OFF', 'ONE', 'REST')[self.phase]:
            raise ValueError('unexpected restart transition')
        if slot not in (1, 2, 3) or self.phase and slot != self.first:
            raise ValueError('incorrect first returning slot')
        if action == 'OFF':
            self.first = slot
            for i in (1, 2, 3):
                stop(i)
        elif action == 'ONE':
            start(slot)
        else:
            for i in (1, 2, 3):
                if i != slot:
                    start(i)
        self.phase += 1

    def record_boot(self, slot, value):
        if slot not in (1, 2, 3, 4):
            raise ValueError('not a guest slot')
        boots = self.boots.setdefault(slot, [])
        if value in boots or len(boots) >= (1 if slot == 4 else 2):
            raise RuntimeError('unexpected guest boot identity')
        boots.append(value)

    def check(self, traffic):
        if self.phase != 3 or len({v for boots in self.boots.values() for v in boots}) != 7:
            raise RuntimeError('missing a distinct boot or a restart stage')
        if any(phase == 1 or phase == 2 and svc == 19201 for phase, _, _, svc in traffic):
            raise RuntimeError('forwarded voter traffic while no peer could participate')
        if not (traffic[2, 4, self.first, 19202] and traffic[2, self.first, 4, 19202]):
            raise RuntimeError('missing lone-voter service traffic')
        if {a for phase, a, b, svc in traffic if phase == 3 and svc == 19201} != {1, 2, 3}:
            raise RuntimeError('not all reopened voters exchanged Raft traffic')
        print('seven distinct boots; same three private voter images; isolated restart slot', self.first)
