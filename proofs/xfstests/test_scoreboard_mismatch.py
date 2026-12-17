#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the local scoreboard with a pinned check-style mismatch report."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import tempfile


CHECKER = r'''#!/bin/sh
set -eu
[ "$*" = '-fuse generic/101 generic/102 generic/103 generic/104' ]
mkdir -p "$RESULT_BASE/generic"
printf 'unexpected line\n' >"$RESULT_BASE/generic/102.out.bad"
printf 'stale output\n' >"$RESULT_BASE/generic/101.out.bad"
printf 'generic/101 1s ... 2s\n'
printf 'generic/102 3s ... - output mismatch (see %s/generic/102.out.bad)\n' "$RESULT_BASE"
printf '    -expected line\n    +unexpected line\n'
printf 'generic/103 [failed, exit status 7]\n'
printf 'generic/104 [not run] fixture skip\n'
printf 'Ran: generic/101 generic/102 generic/103 generic/104\n'
printf 'Not run: generic/104\nFailures: generic/102 generic/103\nFailed 2 of 4 tests\n'
exit 1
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
        for results_name in ('results', 'failed-job'):
            output = work / f'scoreboard-{results_name}'
            env = dict(PATH=f'{work}:/usr/bin:/bin', TIDEFS_XFSTESTS_RESULTS_DIR=str(work / results_name))
            result = sp.run([daemon, 'xfstests-harness', '--tests', 'generic/101', 'generic/102',
                             'generic/103', 'generic/104', '--no-exclude', '--out', output],
                            env=env, text=True, capture_output=True, timeout=5)
            assert result.returncode == 0, (result.stdout, result.stderr)
            report = json.loads((output / 'scoreboard.json').read_text())
            assert report['summary'] == dict(total=4, passed=1, failed=1, skipped=1, diff=1), report
            passed, diff, fail, skip = report['results']
            assert [(row['test'], row['status']) for row in report['results']] == [
                ('generic/101', 'pass'), ('generic/102', 'diff'),
                ('generic/103', 'fail'), ('generic/104', 'skip')]
            assert 'output_diff' not in passed, passed
            assert diff['output_diff'] == 'unexpected line\n' and 'duration_secs' not in diff, diff
            assert '[failed, exit status 7]' in fail['reason'], fail
            assert '[not run] fixture skip' in skip['reason'], skip
            markdown = (output / 'scoreboard.md').read_text()
            assert 'unexpected line' in markdown and 'stale output' not in markdown, markdown
    print('POSIX scoreboard: timed mismatch kept its row, diff status and exact output evidence')


if __name__ == '__main__':
    main()
