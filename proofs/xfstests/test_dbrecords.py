# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""A complete binary trace with a zero key, colliding inserts and all read slots."""
from pathlib import Path
import subprocess
import sys
import tempfile


def main(executable):
    def event(tag, key, status, value=b''):
        return tag + key.to_bytes(2,'big') + status + value
    keys = [0, 65535, 100, 256]
    # Equal checksum prefixes; unique tails contain NUL and non-ASCII bytes.
    vals = [bytes(100) + bytes([i])*876 for i in [0, 255, 130, 10]]
    colliding = bytes(975) + b'X'
    recs = [b'DB01']
    for i in range(1000):
        n = i % len(keys)
        recs.append(event(b'P', keys[n], b'+' if i<4 else b'=', vals[n] if i<4 else colliding))
    recs.append(b'O')
    for p in range(5):
        for tag in [b'S', b'R']:
            for i in range(1000):
                k = i % 4 if tag==b'S' else (i*3+p)%4
                recs.append(event(tag, keys[k], b'+', vals[k]))
    recs.append(b'Z')
    with tempfile.TemporaryDirectory() as work:
        path = Path(work)/'010.dbrecords'
        def expect(frames, rc):
            with path.open('wb') as f: f.writelines(frames)
            result = subprocess.run([executable,path],capture_output=True)
            if result.returncode != rc: raise AssertionError((rc,result.returncode,result.stderr))
        expect(recs,0)
        for idx,r in [(1,event(b'P',0,b'=',vals[0])),(5,event(b'P',0,b'+',colliding)),
                      (1002,event(b'S',0,b'+',colliding)),(1002,event(b'S',65535,b'+',vals[1])),
                      (2002,event(b'R',0,b'!')),(2002,event(b'R',1,b'+',vals[0]))]:
            expect(recs[:idx]+[r]+recs[idx+1:],1)
        for rs in [recs[:-1],recs[:1001]+recs[1002:],recs+[b'Z'],recs[:10]+recs[11:],
                   recs[:1002]+[event(b'S',0,b'!')]+recs[1003:-1]]: expect(rs,2)
    print('generic/010: 1000 inserts and 10000 reopened reads matched; tail, duplicate and coverage faults rejected')

if __name__ == '__main__':
    main(sys.argv[1])
