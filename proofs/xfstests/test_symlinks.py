# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read the same chain through real syscalls. The fixture is owned by this run."""
from pathlib import Path
import subprocess
import sys
import tempfile


def main(executable, scratch):
    with tempfile.TemporaryDirectory(dir=scratch) as root, tempfile.TemporaryDirectory() as work:
        root, trace = Path(root), Path(work) / '005.symlinks'
        def capture():
            return subprocess.check_output([executable, '--capture', root], text=True)
        def check(data, expected):
            trace.write_text(data)
            result = subprocess.run([executable, trace], capture_output=True, text=True)
            if result.returncode != expected:
                raise AssertionError((result.returncode, result.stderr, data))
        previous = 'empty_file'
        (root / previous).touch()
        for i in range(50):
            name = f'symlink_{i:02}'
            (root / name).symlink_to(previous)
            previous = name
        (root / 'symlink_self').symlink_to('symlink_self')
        baseline = capture()
        check(baseline, 0)
        prefix = sum(s.endswith('\thead') for s in baseline.splitlines())
        # Exact errno, identity, self-loop and monotone prefix all matter.
        for data in [baseline.replace('\tELOOP\n', '\tENOENT\n', 1),
                     baseline.replace('\thead\n', '\twrong-inode\n', 1),
                     baseline.replace('\thead\n', '\tELOOP\n'),
                     baseline.replace('\tELOOP\n', '\thead\n'),
                     baseline.replace('symlink_self\tsymlink_self\tELOOP',
                                      'symlink_self\tsymlink_self\thead')]:
            check(data, 1)
        # Every admissible cutoff is accepted; a later success after a refusal
        # is not. Don't bake a host-dependent limit into the test.
        keys = [line.rsplit('\t',1)[0] for line in baseline.splitlines()]
        for k in range(1,50):
            data = [key + ('\thead\n' if i < k else '\tELOOP\n') for i,key in enumerate(keys)]
            check(''.join(data), 0)
        data = [key + ('\thead\n' if i in (0,2) else '\tELOOP\n') for i,key in enumerate(keys)]
        check(''.join(data), 1)
        for malformed in ['', baseline[:-1], baseline + baseline, baseline.split('\n',1)[1],
                          baseline.replace('symlink_00\t', 'symlink_01\t', 1)]:
            check(malformed, 2)
        # A redirect to a different regular inode with the same data should
        # not be excused by the ELOOP errors still seen on the deeper paths.
        (root / 'decoy').touch()
        (root / 'symlink_00').unlink()
        (root / 'symlink_00').symlink_to('decoy')
        decoy = capture()
        assert '\twrong-inode\n' in decoy and '\tELOOP\n' in decoy
        check(decoy, 1)
        print(f'generic/005: {prefix}/50 links reached the head; self returned ELOOP; redirected chain rejected')

if __name__ == '__main__':
    main(*sys.argv[1:])
