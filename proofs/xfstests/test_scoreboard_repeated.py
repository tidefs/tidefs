#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check one local scoreboard verdict per row across two checker attempts."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import tempfile


CHECK = r'''#!/bin/sh
set -eu
[ "$*" = '-fuse -i 2 generic/101 generic/102 generic/103 generic/104 generic/105 generic/106 generic/107 generic/108' ]
mkdir -p "$RESULT_BASE/generic"
printf 'an explicit mismatch\n' > "$RESULT_BASE/generic/105.out.bad"
cat <<'EOF'
generic/101 [failed, exit status 1]
generic/102 2s ... - output mismatch (see results/generic/102.out.bad)
generic/103 [not run] prerequisite unavailable
generic/104 4s
generic/105 [failed, exit status 3]
generic/106 6s
generic/108 8s
Ran: generic/101 generic/102 generic/103 generic/104 generic/105 generic/106 generic/108
Not run: generic/103
Failures: generic/101 generic/102 generic/105
Failed 3 of 7 tests

generic/101 11s
generic/102 12s
generic/103 13s
generic/104 4s ... [failed, exit status 2]
generic/105 5s ... - output mismatch (see results/generic/105.out.bad)
generic/106 6s ... [13:00:00] [13:00:03] 3s
generic/108 8s ... [not run] later prerequisite unavailable
Ran: generic/101 generic/102 generic/103 generic/104 generic/105 generic/106 generic/108
Not run: generic/108
Failures: generic/104 generic/105
Failed 2 of 7 tests
EOF
exit 1
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('daemon', type=Path)
    args = parser.parse_args()
    daemon = args.daemon.resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix='scoreboard-repeats-') as name:
        work = Path(name)
        checker = work / 'checker'
        checker.write_text(CHECK)
        checker.chmod(0o700)
        mount = work / 'mount'
        mount.mkdir()
        out = work / 'board'
        env = dict(PATH='/usr/bin:/bin', TMPDIR=name,
                   TIDEFS_SCOREBOARD_CHECKER_PATH=str(checker), TIDEFS_SCOREBOARD_MOUNT=str(mount),
                   TIDEFS_XFSTESTS_CHECK_ARGS='-fuse -i 2',
                   TIDEFS_XFSTESTS_TESTS=' '.join(f'generic/{i}' for i in range(101, 109)),
                   TIDEFS_XFSTESTS_RESULTS_DIR=str(work / 'results'))
        reply = sp.run([daemon, 'score-posix', '--out', out], env=env, text=True,
                       capture_output=True, timeout=15)
        assert reply.returncode == 0, (reply.stdout, reply.stderr)
        report = json.loads((out / 'scoreboard.json').read_text())
        assert [row['test'] for row in report['results']] == [f'generic/{i}' for i in range(101, 109)]
        observed = [(row['status'], row.get('duration_secs')) for row in report['results']]
        expected = [('fail', None), ('diff', None), ('skip', None), ('fail', None),
                    ('fail', None), ('pass', 3), ('skip', None), ('skip', None)]
        assert observed == expected, (observed, report['summary'])
        assert report['summary'] == dict(total=8, passed=1, skipped=3, failed=3, diff=1), report
        assert report['results'][4]['output_diff'] == 'an explicit mismatch\n', report
        for i, reason in ((0, '[failed, exit status 1]'), (1, 'output mismatch'),
                          (2, 'prerequisite unavailable'), (3, '[failed, exit status 2]'),
                          (4, '[failed, exit status 3]'), (6, 'xfstests exited with code 1'),
                          (7, 'later prerequisite unavailable')):
            assert reason in report['results'][i]['reason'], report['results'][i]
    print('local scoreboard preserved all non-pass verdicts and only timed the all-pass row')


if __name__ == '__main__':
    main()
