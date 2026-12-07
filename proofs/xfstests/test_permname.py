# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the packaged collector and extracted predicate on independent name sets."""
from itertools import product
from pathlib import Path
import os
import subprocess
import sys
import tempfile


def main(executable, scratch):
    names = [''.join(xs) for xs in product('abcd', repeat=6)]
    with tempfile.TemporaryDirectory(dir=scratch) as root, tempfile.TemporaryDirectory() as work:
        fixture, trace = Path(root), Path(work) / '006.permname'
        for phase in ('a', 'b'):
            folder = fixture / phase
            folder.mkdir()
            for name in names:
                (folder / name).touch()
        def capture():
            return subprocess.check_output([executable, '--capture', fixture], text=True)
        def expect(text, rc):
            trace.write_text(text)
            result = subprocess.run([executable, trace], capture_output=True, text=True)
            if result.returncode != rc:
                raise AssertionError((rc, result.returncode, result.stderr))
        def phase(tag, entries):
            return f'{tag} {len(entries)}\n' + ''.join(f'{key}\treg\tzero\tone\n' for key in entries) + f'end {tag}\n'
        baseline = capture()
        expect(baseline, 0)
        expect(phase('single', names[::-1]) + phase('multi', names[::2] + names[1::2]), 0)
        for folder in (fixture/'a', fixture/'b'):
            # Preserve the entry count, even if the wrong name contains LF.
            (folder/'aaaaaa').rename(folder/'wrong\nend multi')
            assert len(list(folder.iterdir())) == 4096
            expect(capture(), 1)
            (folder/'wrong\nend multi').rename(folder/'aaaaaa')
        # Identical name sets, but not the objects produced by creat/close.
        slot = fixture/'b'/'aaaaaa'
        slot.unlink(); slot.mkdir()
        expect(capture(), 1)
        slot.rmdir(); slot.symlink_to('aaaaab')
        expect(capture(), 1)
        slot.unlink(); os.link(fixture/'b'/'aaaaab', slot)
        expect(capture(), 1)
        slot.unlink(); slot.write_bytes(b'x')
        expect(capture(), 1)
        slot.write_bytes(b'')
        expect(capture(), 0)
        expect(baseline.replace('aaaaaa\treg\tzero\tone', 'aaaaaa\tmissing', 1), 1)
        expect(phase('single', [names[1]] + names[1:]) + phase('multi', names), 1)
        expect(phase('single', names) + phase('multi', names[:-1]), 1)
        for broken in [baseline[:baseline.index('multi ')], baseline + baseline, baseline[:-1],
                       baseline.replace('\tzero\tone', '\tunknown\tone', 1),
                       baseline.replace('end single\n','',1), baseline.replace('single 4096','single 4095',1)]:
            expect(broken, 2)
    print('generic/006: both 4096-file listings matched; wrong names, types, sizes and link counts rejected')

if __name__ == '__main__':
    main(*sys.argv[1:])
