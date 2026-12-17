#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the host scoreboard with a bounded checker that writes to both pipes."""
import argparse
import json
import os
from pathlib import Path
import subprocess as sp
import tempfile


CHECKER = '''#!/bin/sh
set -eu
[ "$*" = '-fuse generic/101 generic/102' ]
printf 'generic/101 1s\\n'
head -c 2097152 /dev/zero >&2
printf '\\ngeneric/101 failed\\ngeneric/102 2s\\n' >&2
if [ "$FIXTURE_EXIT" -ne 0 ]; then exit "$FIXTURE_EXIT"; fi
printf 'generic/102 2s\\n'
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('daemon', type=Path)
    args = parser.parse_args()
    daemon = args.daemon.resolve(strict=True)
    with tempfile.TemporaryDirectory() as work:
        work = Path(work)
        checker = work / 'xfstests-check'
        checker.write_text(CHECKER)
        checker.chmod(0o700)
        for status in (0, 7):
            env = dict(PATH=f'{work}:/usr/bin:/bin', FIXTURE_EXIT=str(status))
            out = work / str(status)
            result = sp.run([daemon, 'xfstests-harness', '--tests', 'generic/101', 'generic/102',
                             '--no-exclude', '--out', out], env=env, text=True, capture_output=True,
                            timeout=5)
            assert result.returncode == 0, (status, result.stdout, result.stderr)
            report = json.loads((out / 'scoreboard.json').read_text())
            assert report['summary'] == dict(total=2, passed=2 if status == 0 else 1,
                                              failed=0, skipped=int(status != 0), diff=0), report
            first, second = report['results']
            assert (first['test'], first['status'], first['duration_secs']) == ('generic/101', 'pass', 1)
            assert second['test'] == 'generic/102', second
            if status:
                assert second['status'] == 'skip' and second['reason'] == 'xfstests exited with code 7', second
            else:
                assert second['status'] == 'pass' and second['duration_secs'] == 2, second
            assert (out / 'scoreboard.valid').read_text() == 'true\n'
            assert (out / 'scoreboard.md').is_file()
    print('POSIX scoreboard: drained 2 MiB of stderr without using it as row evidence; child status preserved')


if __name__ == '__main__':
    main()
