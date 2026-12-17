#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the Linux scoreboard launcher and daemon against a prepared checkout."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import tempfile


# Bounded stand-in for check. It never mounts or formats anything.
CHECK = r'''#!/bin/sh
set -eu
[ "$PWD" = "$FIXTURE_CHECKOUT" ]
[ "$0" = "$FIXTURE_CHECK" ]
[ "$#" -eq 6 ]
[ "$1" = -fuse ] && [ "$2" = -T ] && [ "$3" = -E ]
[ "$4" = "$TIDEFS_XFSTESTS_EXCLUDE" ]
[ "$5" = generic/101 ] && [ "$6" = generic/102 ]
[ "$TEST_DEV" = "$TIDEFS_SCOREBOARD_MOUNT" ]
[ "$TEST_DIR" = "$TIDEFS_SCOREBOARD_MOUNT/xfstests-test" ]
[ "$SCRATCH_DEV" = "$TIDEFS_SCOREBOARD_MOUNT" ]
[ "$SCRATCH_MNT" = "$TIDEFS_SCOREBOARD_MOUNT/xfstests-scratch" ]
[ "$FSTYP" = fuse ]
[ -d "$TEST_DIR" ] && [ -d "$SCRATCH_MNT" ]
printf '%s\n' "$0" "$PWD" "$@" >"$RESULT_BASE/fixture.received"
printf 'generic/101 [18:00:00] [18:00:01] 1s\n'
printf 'generic/102 2s\n'
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('daemon', type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    daemon = args.daemon.resolve(strict=True)
    with tempfile.TemporaryDirectory() as work:
        work = Path(work)
        private_bin = work / 'bin'
        private_bin.mkdir()
        (private_bin / 'tidefs-posix-filesystem-adapter-daemon').symlink_to(daemon)
        exclude = work / 'exclude list'
        exclude.write_text('# fixture exclusion list\n')
        for layout in ('check', 'bin/check'):
            checkout = work / ('prepared ' + layout.replace('/', '-'))
            check = checkout / layout
            check.parent.mkdir(parents=True)
            check.write_text(CHECK)
            check.chmod(0o700)
            mount = checkout / 'mount'
            mount.mkdir()
            output = checkout / 'scoreboard'
            env = dict(PATH=f'{private_bin}:/usr/bin:/bin', TMPDIR=str(work),
                       TIDEFS_XFSTESTS_DIR=str(checkout), TIDEFS_XFSTESTS_TESTS='generic/101 generic/102',
                       TIDEFS_XFSTESTS_CHECK_ARGS='-fuse -T', TIDEFS_XFSTESTS_EXCLUDE=str(exclude),
                       FIXTURE_CHECKOUT=str(checkout), FIXTURE_CHECK=str(check))
            command = ['bash', root / 'nix/tidefs-posix-scoreboard.sh', '--out', output]
            result = sp.run(command, env=dict(env, TIDEFS_SCOREBOARD_MOUNT=str(mount)),
                            text=True, capture_output=True, timeout=10)
            assert result.returncode == 0, (result.stdout, result.stderr)
            report = json.loads((output / 'scoreboard.json').read_text())
            assert report['summary'] == dict(total=2, passed=2, failed=0, skipped=0, diff=0), report
            assert [(r['test'], r['status'], r['duration_secs']) for r in report['results']] == [
                ('generic/101', 'pass', 1), ('generic/102', 'pass', 2)]
            results = output / 'xfstests-results'
            assert (results / 'fixture.received').read_text().splitlines() == [
                str(check), str(checkout), '-fuse', '-T', '-E', str(exclude), 'generic/101', 'generic/102']
            assert (output / 'mount-helper/xfstests-check').resolve() == output / 'run-xfstests.sh'
            without_mount = checkout / 'without-mount'
            missing_mount = sp.run(command[:-1] + [without_mount], env=env, text=True,
                                   capture_output=True, timeout=10)
            assert missing_mount.returncode == 2, (missing_mount.stdout, missing_mount.stderr)
            assert 'TIDEFS_XFSTESTS_DIR requires TIDEFS_SCOREBOARD_MOUNT' in missing_mount.stderr
            assert not (without_mount / 'scoreboard.json').exists()
    print('prepared scoreboard: both checkout layouts executed the exact checker and preserved its rows')


if __name__ == '__main__':
    main()
