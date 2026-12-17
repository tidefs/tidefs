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


INTERRUPTED_CHECKER = r'''#!/bin/sh
set -eu
[ "$*" = '-fuse generic/101 generic/102 generic/103' ]
printf 'generic/101 7s ... 1s\n'
printf 'generic/102 8s ... [18:00:00] [18:00:02] 2s\n'
printf 'generic/103 9s ... [18:00:02]Ran: generic/101 generic/102 generic/103\n'
printf 'Interrupted!\n'
exit 7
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
        checker.write_text(INTERRUPTED_CHECKER)
        out = work / 'interrupted'
        result = sp.run([daemon, 'xfstests-harness', '--tests', 'generic/101', 'generic/102',
                         'generic/103', '--no-exclude', '--out', out],
                        env=dict(PATH=f'{work}:/usr/bin:/bin'), text=True, capture_output=True,
                        timeout=5)
        assert result.returncode == 0, (result.stdout, result.stderr)
        report = json.loads((out / 'scoreboard.json').read_text())
        assert report['summary'] == dict(total=3, passed=2, failed=0, skipped=1, diff=0), report
        assert [(row['test'], row['status'], row.get('duration_secs')) for row in report['results']] == [
            ('generic/101', 'pass', 1), ('generic/102', 'pass', 2), ('generic/103', 'skip', None)]
        assert report['results'][2]['reason'] == 'xfstests exited with code 7', report
    print('POSIX scoreboard: noisy stderr cannot block; prior time alone is not a pass')


if __name__ == '__main__':
    main()
