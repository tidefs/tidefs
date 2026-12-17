#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check explicit checker selection through the Linux launcher and daemon."""
import argparse
import json
from pathlib import Path
import subprocess as sp
import tempfile


CHECK = r'''#!/bin/sh
set -eu
[ "$0" = "$TIDEFS_SCOREBOARD_XFSTESTS_CMD" ]
[ "$TEST_DIR" = "$TIDEFS_SCOREBOARD_MOUNT" ]
[ "$FSTYP" = fuse ]
[ "$#" -eq 6 ]
[ "$1" = -fuse ] && [ "$2" = -T ] && [ "$3" = -E ]
[ "$4" = "$TIDEFS_XFSTESTS_EXCLUDE" ]
[ "$5" = generic/101 ] && [ "$6" = generic/102 ]
printf '%s\n' "$0" "$TEST_DIR" "$@" >"$FIXTURE_RECEIVED"
printf 'generic/101 2s\ngeneric/102 [not run] fixture skip\n'
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('daemon', type=Path)
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[2]
    with tempfile.TemporaryDirectory() as work:
        work = Path(work)
        private_bin = work / 'bin'
        private_bin.mkdir()
        (private_bin / 'tidefs-posix-filesystem-adapter-daemon').symlink_to(
            args.daemon.resolve(strict=True))
        ambient = private_bin / 'xfstests-check'
        ambient.write_text("#!/bin/sh\ntouch \"$FIXTURE_AMBIENT\"\nprintf 'generic/101 77s\\n'\n")
        ambient.chmod(0o700)
        checker = work / 'explicit checker'
        checker.write_text(CHECK)
        checker.chmod(0o700)
        mount = work / 'mount'
        mount.mkdir()
        exclude = work / 'exclude list'
        exclude.write_text('# fixture exclusion list\n')
        received, ambient_called = work / 'received', work / 'ambient-called'
        env = dict(PATH=f'{private_bin}:/usr/bin:/bin', TMPDIR=str(work),
                   TIDEFS_SCOREBOARD_MOUNT=str(mount), TIDEFS_SCOREBOARD_XFSTESTS_CMD=str(checker),
                   TIDEFS_XFSTESTS_TESTS='generic/101 generic/102',
                   TIDEFS_XFSTESTS_CHECK_ARGS='-fuse -T', TIDEFS_XFSTESTS_EXCLUDE=str(exclude),
                   FIXTURE_RECEIVED=str(received), FIXTURE_AMBIENT=str(ambient_called))
        command = ['bash', root / 'nix/tidefs-posix-scoreboard.sh', '--out']
        output = work / 'scoreboard'
        result = sp.run(command + [output], env=env, text=True, capture_output=True, timeout=10)
        assert result.returncode == 0, (result.stdout, result.stderr)
        report = json.loads((output / 'scoreboard.json').read_text())
        observed = [(r['test'], r['status'], r.get('duration_secs')) for r in report['results']]
        assert observed == [('generic/101', 'pass', 2), ('generic/102', 'skip', None)], observed
        assert received.read_text().splitlines() == [
            str(checker), str(mount), '-fuse', '-T', '-E', str(exclude), 'generic/101', 'generic/102']
        assert not ambient_called.exists()
        not_executable = work / 'not executable'
        not_executable.write_text(CHECK)
        for i, overrides in enumerate((
                {'TIDEFS_SCOREBOARD_MOUNT': ''},
                {'TIDEFS_SCOREBOARD_XFSTESTS_CMD': 'xfstests-check'},
                {'TIDEFS_SCOREBOARD_XFSTESTS_CMD': str(work / 'missing')},
                {'TIDEFS_SCOREBOARD_XFSTESTS_CMD': str(not_executable)},
                {'TIDEFS_XFSTESTS_DIR': str(work)})):
            refusal = work / f'refusal-{i}'
            result = sp.run(command + [refusal], env=dict(env, **overrides),
                            text=True, capture_output=True, timeout=10)
            assert result.returncode == 2, (overrides, result.stdout, result.stderr)
            assert not (refusal / 'scoreboard.json').exists()
            assert not ambient_called.exists()
    print('explicit scoreboard: selected checker and literal arguments verified; no PATH fallback')


if __name__ == '__main__':
    main()
