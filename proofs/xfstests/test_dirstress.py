# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise wait-order independence, complete worker histories and framing."""
from pathlib import Path
import subprocess
import sys
import tempfile


def run(n, sharing):
    pids = [301+7*i for i in range(n)]  # PID reuse in a different run is valid.
    work = [f'work {i} {p} {i//sharing} 1000 2000 1000\n' for i,p in enumerate(pids)]
    # A child can finish before its parent records even the first launch.
    return (f'begin {n} {sharing} 1000\n' + work[0] + ''.join(f'launch {p}\n' for p in pids)
            + ''.join(reversed(work[1:])) + ''.join(f'join {p} exit 0\n' for p in reversed(pids))
            + 'end empty\n')


def main(executable):
    clean = run(1,1) + run(5,1) + run(5,5)
    with tempfile.TemporaryDirectory() as work:
        path = Path(work)/'011.dirstress'
        def expect(text, rc):
            path.write_text(text)
            result = subprocess.run([executable,path],capture_output=True)
            if result.returncode != rc: raise AssertionError((rc,result.returncode,result.stderr))
        expect(clean,0)
        for a,b in [('join 301 exit 0','join 301 signal 15'), ('join 301 exit 0','join 301 exit 128'),
                    ('2000 1000','1999 1000'), ('2000 1000','2000 999'), ('work 1 308 1','work 1 308 0'),
                    ('work 1 308 0','work 2 315 0'), ('join 308','join 301'),
                    ('launch 308','launch 301'), ('end empty','end residue')]:
            expect(clean.replace(a,b,1),1)
        for bad in [clean[:-10], clean+'end empty\n', clean.replace('work 0 301 0 1000 2000 1000\n','',1),
                    clean.replace('join 301 exit 0\n','',1), clean.replace('launch 301','launch ?'),
                    clean.replace('end empty','end residue',1)[:-10]]:
            expect(bad,2)
    print('generic/011: out-of-order completions accepted; missing workers, wrong directory, short sweep and residue rejected')

if __name__ == '__main__':
    main(sys.argv[1])
