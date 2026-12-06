# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Drop only private voter-to-voter frames. Never disconnect the holder guest."""
from collections import Counter


class Partition:
    def __init__(self):
        self.phase = 0
        self.isolated = None
        self.cuts = []
        self.drops = Counter()

    def change(self, action, n):
        if self.phase >= 3 or action != ('CUT', 'ROTATE', 'HEAL')[self.phase]:
            raise ValueError('unexpected link transition')
        if n not in (1, 2, 3):
            raise ValueError('not a voter slot')
        if action == 'HEAL':
            if n != self.isolated:
                raise ValueError('not the isolated voter')
            self.isolated = None
        else:
            if n in self.cuts:
                raise ValueError('rotation must restore the previous voter')
            self.isolated = n
            self.cuts.append(n)
        self.phase += 1

    def drop(self, i, j):
        if i != j and 4 not in (i, j) and self.isolated in (i, j):
            self.drops[self.phase, i, j] += 1
            return True
        return False

    def check(self, traffic):
        if self.phase != 3 or self.isolated is not None:
            raise RuntimeError('did not restore the links')
        for phase, cut in enumerate(self.cuts, 1):
            x, y = sorted({1, 2, 3} - {cut})
            if not (traffic[phase, x, y, 19201] and traffic[phase, y, x, 19201]):
                raise RuntimeError('missing bidirectional majority traffic')
            blocked = [(a, b) for n in (x, y) for a, b in ((cut, n), (n, cut))]
            if any(traffic[phase, a, b, 19201] for a, b in blocked):
                raise RuntimeError('isolated Raft stream forwarded')
            if not any(self.drops[phase, a, b] for a, b in blocked):
                raise RuntimeError('no observed dropped frames')
            if not (traffic[phase, 4, cut, 19202] and traffic[phase, cut, 4, 19202]):
                raise RuntimeError('no bidirectional client traffic to isolated voter')
        last = self.cuts[-1]
        if not (traffic[3, 4, last, 19202] and traffic[3, last, 4, 19202]):
            raise RuntimeError('no bidirectional client traffic to healed voter')
        print('four live guests; restored links after isolating slots', self.cuts,
              '; dropped frames (phase, source, destination):', dict(self.drops))
