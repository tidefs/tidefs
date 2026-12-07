# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the packaged join/root observer with native children, not Linux fsstress."""
from pathlib import Path
from itertools import permutations
import subprocess
import sys
import tempfile


DRIVER = r'''
#define _LARGEFILE64_SOURCE 1
#ifdef __APPLE__
#define stat64 stat
#define lstat64 lstat
#endif
#include "xfstests-fsstress-observer.h"
#include <stdlib.h>
#include <string.h>
int main(int argc, char **argv) {
    if (argc != 4) return 2;
    int n = atoi(argv[1]), launched = 0;
    const char *fault = argv[2];
    volatile sig_atomic_t stopped = 0;
    fs_trace_fd = open(argv[3], O_WRONLY|O_APPEND);
    if (fs_trace_fd < 0) return 2;
    fs_note("begin %d 1000 1 %d 0 0\n", n, n != 4);
    for (int i = 0; i < n; i++) {
        char path[16]; snprintf(path, sizeof(path), "p%x", i);
        pid_t child = fork();
        if (child < 0) break;
        if (!child) {
            struct stat64 st;
            if (mkdir(path, 0700) || chdir(path)) _exit(4);
            if (!i && !strcmp(fault,"early")) _exit(7);
            if (!i && !strcmp(fault,"signal")) raise(SIGTERM);
            int count = 0;
            while (count < 1000) { if (lstat64(".", &st)) _exit(4); count++; }
            fs_note("work %d %d %llu %llu %d %d\n", i, (int)getpid(),
                    (unsigned long long)st.st_dev, (unsigned long long)st.st_ino,
                    n == 4 ? count : 0, n == 4 ? 0 : count);
            _exit(0);
        }
        launched++; fs_note("launch %d\n", (int)child);
    }
    int failed = fs_join(launched, n, &stopped);
    if (!strcmp(fault,"rebind") && (rename("p0","old") || mkdir("p0",0700))) return 3;
    fs_roots(n); fs_note("end\n");
    return failed;
}
'''


def main(checker):
    inc = Path(__file__).resolve().parents[2]/'nix/vm'
    with tempfile.TemporaryDirectory() as work:
        w = Path(work)
        (w/'native.c').write_text(DRIVER)
        subprocess.run(['cc','-std=gnu99','-Wall','-Werror','-I',inc,w/'native.c','-o',w/'native'],check=True)
        def capture(fault):
            trace = w/(fault+'.fsstress')
            trace.touch()
            for n in (1,20,4):
                d = w/f'{fault}-{n}'
                d.mkdir()
                r = subprocess.run([w/'native',str(n),fault,trace],cwd=d)
                assert r.returncode == int(fault in ('early','signal')), (fault,r.returncode)
            return trace.read_text()
        def expect(text, rc):
            path = w/'013.fsstress'
            path.write_text(text)
            r = subprocess.run([checker,path],capture_output=True)
            if r.returncode != rc: raise AssertionError((rc,r.returncode,r.stderr))
        clean = capture('good')
        expect(clean,0)
        # A child can log before its parent logs the fork. The other edges
        # in this one-worker run are fixed. Replay every order of its four
        # intact records rather than dropping a record or changing its PID.
        first, rest = clean.split('end\n',1)
        header, *events = first.splitlines(True)
        for order in permutations(events):
            kinds = [line.split()[0] for line in order]
            possible = kinds in (['launch','work','join','root'], ['work','launch','join','root'])
            expect(header+''.join(order)+'end\n'+rest, 0 if possible else 2)
        rebound = capture('rebind')
        expect(rebound,1)
        for fault in ('early','signal'): expect(capture(fault),2) # parent already failed, incomplete history
        phase, final = clean.rsplit('begin 4 ',1)
        header, *events = final.splitlines(True)
        launch = [s for s in events if s.startswith('launch ')]  # parent fork order
        work = sorted(s for s in events if s.startswith('work '))  # slot order
        joins = {s.split()[1]:s for s in events if s.startswith('join ')}
        wait = [joins[s.split()[1]] for s in launch]
        roots = [s for s in events if s.startswith('root ')]
        def replay(actions, rc):
            expect(phase+'begin 4 '+header+''.join(actions+roots)+'end\n',rc)
        # Worker 3 finishes before 2; reports and waits can interleave.
        replay(launch+work[:2]+[work[3],wait[3],work[2],wait[2],wait[0],wait[1]],0)
        replay([work[1]]+launch+[work[0]]+work[2:]+wait,2)  # slot 1 before fork of slot 0 was logged
        replay(launch[:3]+[work[0],wait[0],launch[3]]+work[1:]+wait[1:],2)
        replay(launch+work[:2]+[wait[0],wait[1],work[3],wait[2],work[2],wait[3]],2)
        def change(line, transform):
            rows=final.splitlines(True); idx=next(i for i,s in enumerate(rows) if s.startswith(line))
            rows[idx]=transform(rows[idx]); return phase+'begin 4 '+''.join(rows)
        expect(change('work ',lambda s: s.replace(' 1000 0\n',' 999 1\n')),1)
        expect(change('work ',lambda s: s.replace(' 1000 0\n',' 999 0\n')),1)
        expect(change('join ',lambda s: s.replace('exit 0','exit 5')),1)
        expect(change('root 0 ',lambda _: 'absent 0\n'),1)
        expect(change('work ',lambda s: ''),2)
        expect(clean+'end\n',2)
        expect(clean[:-1],2)  # torn final write, not a complete end record
        expect(clean.replace('begin 20 1000','begin 20 1'),2)
        expect(rebound[:-4],2)
    print('generic/013: 25 native workers and 25000 returned stat calls matched; impossible worker/root order, early exit and torn records rejected')

if __name__ == '__main__':
    main(sys.argv[1])
