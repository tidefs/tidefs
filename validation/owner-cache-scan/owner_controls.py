#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Write synthetic replacement controls for owner_demand.py --replay."""

import argparse
import json
from random import Random

from owner_demand import scan, switch


def control(count, *, stay=False, warm=False, shuffle=False):
    a, b = list(range(count)), list(range(count, 2 * count))
    order = Random(954)
    if shuffle:
        order.shuffle(a)
        order.shuffle(b)
    first_repeat = order.sample(b, count) if shuffle else b
    by_phase = {'A-prime': a, 'B1': b}
    if warm:
        by_phase.update({'A-prime2': a, 'A1': a})
    if stay:
        by_phase.update(B2=first_repeat, B3=b)
    else:
        by_phase.update(Ar1=a, Ar2=a)
    _, phases = switch(count)
    return dict(set_files=count, threshold=False, phases=[
        dict(name=name, reads=[[i, 0, scan.WIDTH] for i in by_phase.get(name, ())])
        for name, _ in phases
    ])


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reverse', action='store_true', help='reverse the order of the mounts')
    args = parser.parse_args()
    rows = [control(127, stay=True), control(127, stay=True, shuffle=True),
            control(127), control(127, warm=True), control(63, stay=True)]
    for row in reversed(rows) if args.reverse else rows:
        print(json.dumps(row))
    print(json.dumps({'verified_files': scan.HOT + scan.MAX_SCAN}))
