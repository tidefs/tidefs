import re
import sys
from collections import Counter, defaultdict
from pathlib import Path
from statistics import median

def timing():
    groups = defaultdict(list)
    for line in Path('paired.log').read_text().splitlines():
        if m := re.match(r'M2:durable-overwrite (\S+) ops/s (\S+) ms-p95', line):
            last = tuple(map(float, m.groups()))
        if m := re.fullmatch(r'pair(\d+)-(\w+) \w+ M2:exact-64MiB', line):
            groups[m[2]].append((int(m[1]), *last))
    for arm, runs in sorted(groups.items()):
        print(arm, sorted(runs), [median(col) for col in zip(*[r[1:] for r in runs])])
    if sorted(map(len, groups.values())) != [3, 3, 3]:
        raise ValueError('incomplete paired test')

def trace():
    phases = defaultdict(list)
    seq = defaultdict(list)
    f = Path('probe-trace/trace/trace.console')
    for line in f.read_text().splitlines():
        if not line.startswith('M2:trace '):
            continue
        m, op, kind, off, count, start, end, rc = line.split()[1:]
        if int(rc) < 0: raise ValueError('traced operation failed')
        if op == 'get':
            phases[(m, op, kind)].append((int(end) - int(start)) / 1e6)
            continue
        if kind != '-' and (op != 'write' or kind.startswith('reclaim-header')):
            seq[m].append(kind)
        if op in ('fsync','fdatasync'):
            phase = '+'.join(seq[m]) or 'no-classified-write'
            phases[(m, op, phase)].append((int(end) - int(start)) / 1e6)
            seq[m].clear()
        else:
            phases[(m, op, kind)].append((int(end) - int(start)) / 1e6)
    for key, sums in sorted(phases.items()):
        vals = sorted(sums)
        print('/'.join(key), len(vals), 'ms median %.3f p95 %.3f total %.3f' % (median(vals), vals[(95*len(vals)+99)//100-1], sum(vals)))

if sys.argv[1:] == ['trace']:
    trace()
else:
    timing()
