# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Cold-reboot only reader VM 5. Serial controls carry no delegation evidence."""
from restart_disks import private_disk


class HolderRestart:
    def __init__(self, mode):
        if mode not in (b'SAVED', b'DRAINED', b'PINNED'):
            raise ValueError('unknown holder cut')
        self.mode = mode
        self.phase = 0
        self.asked = self.armed = False
        self.images, self.boots = {}, {}
        self.passed, self.done, self.exited = set(), set(), set()

    def disk(self, out, reopening):
        return private_disk(self.images, out, 5, reopening, 'reader', 64)

    def record_boot(self, slot, value):
        boots = self.boots.setdefault(slot, [])
        if any(value in group for group in self.boots.values()) or (boots and not
                (slot == 5 and self.phase == 2 and len(boots) == 1)):
            raise RuntimeError('unexpected kernel boot identity')
        boots.append(value)

    def start_cut(self, listening, tell):
        if (self.asked and not self.armed and listening == {1, 2, 3} and
                set(self.boots) == {1, 2, 3, 4, 5}):
            self.armed = True
            tell(self.mode)

    def console(self, slot, line, listening, stop, start, tell):
        if line == b'S9-ASK-CUT':
            if slot != 4 or self.asked or self.phase != 0:
                raise RuntimeError('unexpected mode request')
            self.asked = True
        elif line.startswith(b'S9-READER-CUT '):
            if (slot != 5 or line != b'S9-READER-CUT ' + self.mode or not self.armed or
                    self.phase != 0 or listening != {1, 2, 3} or set(self.boots) != {1, 2, 3, 4, 5}):
                raise RuntimeError('unexpected reader cut')
            stop(5)
            self.phase = 1
            tell(b'READER-OFF')
        elif line == b'S9-REOPEN-READER':
            if slot != 4 or self.phase != 1:
                raise RuntimeError('unexpected reopen')
            start(5)
            self.phase = 2
        elif line.startswith(b'five guests:'):
            print(line.decode(), flush=True)
        elif line.startswith(b'test result: ok. 1 passed;'):
            self.passed.add(slot)
        elif line == b'S9-QUORUM-EXIT=0':
            self.done.add(slot)

    def check(self, stopped, traffic):
        if (stopped or self.phase != 2 or set(self.boots) != {1, 2, 3, 4, 5} or
                len(self.boots[5]) != 2 or self.passed != self.done or self.done != {4, 5}):
            raise RuntimeError('reader did not reboot separately from writer and voters')
        if any(phase == 1 and 5 in (src, dst) for phase, src, dst, _ in traffic):
            raise RuntimeError('reader service traffic while stopped')
        for phase, holder in ((0, 5), (1, 4), (2, 4), (2, 5)):
            if not any(traffic[phase, holder, n, 19202] and traffic[phase, n, holder, 19202]
                       for n in (1, 2, 3)):
                raise RuntimeError('missing bidirectional authority traffic at restart boundary')
        print('six kernel boots, one reader disk; cut:', self.mode.decode())
