# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check identity and errno transitions, including reuse and framing priority."""
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


def main(executable):
    high = '18446744073709551615'
    ops = [f'C nametest.1 {high}', 'C nametest.2 7', 'E nametest.1 0',
           f'L nametest.1 {high}', 'U nametest.1 0', 'N nametest.1 0',
           'M nametest.1 0', f'C nametest.3 {high}']
    pad = 'N nametest.100 0\n' * (100000 - len(ops))
    finish = 'cleanup\nD nametest.2 0\nD nametest.3 0\nend empty\n'
    good = '\n'.join(ops) + '\n' + pad + finish
    with tempfile.TemporaryDirectory() as work:
        suite = Path(work)
        (suite/'src').mkdir()
        checker = Path(shutil.copy2(executable, suite/'src'))
        ref = suite/'tests/generic/007.out'
        ref.parent.mkdir(parents=True)
        # A small hand-derived prefix and a repeated absent-name lookup exercise
        # the decoder without needing a built xfstests suite. The real package
        # independently generates the full seed-1 schedule and checks its SHA.
        plan = ref.with_suffix('.choices')
        plan.write_text('C nametest.1\nC nametest.2\nC nametest.1\nL nametest.1\n'
                        'U nametest.1\nL nametest.1\nU nametest.1\nC nametest.3\n' +
                        'L nametest.100\n' * (100000 - len(ops)))
        def category(label, ok, refused, errno):
            total = ok + refused
            return f'{label}: {ok:6d} OK, {refused:6d} {errno}  ({total:6d} total, {refused*100//total:2d}% {errno})\n'
        summary = (category('creates', 3, 1, 'EEXIST') + category('removes', 1, 1, 'ENOENT') +
                   category('lookups', 1, 99993, 'ENOENT') +
                   'total  :      5 OK,  99995 w/error (100000 total, 99% w/error)\n\ncleanup:      2 removes\n')
        ref.write_text(summary)
        path = suite/'007.nametest'
        def expect(text, rc):
            path.write_text(text)
            result = subprocess.run([checker, path], capture_output=True)
            if result.returncode != rc:
                raise AssertionError((rc, result.returncode, result.stderr))
        expect(good, 0)
        for a,b in [('C nametest.2 7', f'C nametest.2 {high}'),
                    (f'L nametest.1 {high}', 'L nametest.1 7'),
                    ('D nametest.3 0','X nametest.3 0'), ('end empty','end residue')]:
            expect(good.replace(a,b,1), 1)
        for a,b in [('E nametest.1', 'E nametest.10'), ('U nametest.1','U nametest.3'),
                    ('N nametest.1 0','N nametest.2 0'), ('M nametest.1 0','M nametest.2 0')]:
            expect(good.replace(a,b,1), 2)
        # Legal namespace transitions and a full length do not establish
        # workload coverage. Even the two ENOENT buckets must not be swapped.
        expect('N nametest.100 0\n' * 100000 + 'cleanup\nend empty\n', 2)
        expect(good.replace('M nametest.1 0', 'N nametest.1 0', 1), 2)
        expect(good.replace(ops[0], 'X nametest.1 0', 1), 2)
        delayed = good.replace(ops[0], 'K nametest.1 5', 1)
        expect(delayed, 1)
        for cleanup in ('D nametest.3 0\nD nametest.2 0\n', 'D nametest.2 0\n',
                        'D nametest.2 0\nD nametest.2 0\n', 'D nametest.1 0\nD nametest.3 0\n',
                        'X nametest.1 0\nD nametest.3 0\n', 'D nametest.2 0\nD nametest.3 0\nD nametest.4 0\n'):
            for trace in (good, delayed):
                expect(trace.replace('D nametest.2 0\nD nametest.3 0\n', cleanup), 2)
        expect(delayed.replace('M nametest.1', 'N nametest.1', 1), 2)
        expect(delayed[:-1], 2)
        for bad in [good.replace(ops[2]+'\n','',1), good[:-10], good[:-1], good+'end empty\n',
                    good.replace(ops[0], 'C nametest.1 18446744073709551616'),
                    good.replace(ops[0],'X nametest.1 0')[:-10]]:
            expect(bad, 2)
        ref.write_text(summary.replace('99995 w/error', '99994 w/error', 1))
        expect(good, 2)
        ref.unlink()
        expect(good, 2)
        ref.write_text(summary)
        with plan.open('r+b') as f:
            f.truncate(plan.stat().st_size - 1)
        expect(good, 2)
        plan.unlink()
        expect(good, 2)
    print('generic/007: matching schedule and inode reuse accepted; wrong attempts inconclusive; matched close and namespace faults rejected')

if __name__ == '__main__':
    main(sys.argv[1])
