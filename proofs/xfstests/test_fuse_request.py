# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check argument handling in the FUSE xfstests entrypoint before guest setup."""
from pathlib import Path
import subprocess as sp
import tempfile
import textwrap


ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / 'nix/vm/fuse-xfstests-validation.nix').read_text()
DEFAULT = next(line.strip() for line in SOURCE.splitlines() if line.strip().startswith('DEFAULT_TESTS='))
START = SOURCE.index('    KEEP_TMP=0\n')
END = SOURCE.index('    # Normalize positive decimal settings', START)
HOST = SOURCE[START:END].replace("''${", '${')


def request(args, expected, scope='', *, diagnostic=''):
    with tempfile.TemporaryDirectory() as work:
        # Literal validation must not expand a name against the current directory.
        fixture = Path(work) / 'generic'
        fixture.mkdir()
        (fixture / '009').touch()
        result = sp.run(['bash', '-s', '--', *args], cwd=work, text=True, capture_output=True,
                        timeout=5, input='set -euo pipefail\n' + DEFAULT + '\n' + HOST +
                        'printf "staging: %s\\nscope: %s\\nfocused: %s\\n" '
                        '"$TEST_LIST" "$TEST_SCOPE" "$FOCUSED_TESTS"\n')
    if expected is None:
        assert (result.returncode, result.stdout) == (2, ''), (args, result)
        assert diagnostic in result.stderr, (args, result.stderr)
    else:
        focused = int(bool(args))
        assert (result.returncode, result.stdout) == (
            0, f'staging: {expected}\nscope: {scope}\nfocused: {focused}\n'
        ), (args, result)


def dispatch():
    workflow = (ROOT / '.github/workflows/xfstests.yml').read_text()
    entry = workflow.split('      - name: Run target\n', 1)[1].split('      - name:', 1)[0]
    script = textwrap.dedent(entry.split('        run: |\n', 1)[1]).replace('${{ matrix.target }}', 'fuse')
    fixture = '''
set -euo pipefail
ARTIFACT_ROOT=/fixture/artifacts
WORK_ROOT=/fixture/work
XFSTESTS_TESTS=$1
timeout() { printf '%s\\n' "$@"; }
'''
    expected = ['--foreground', '14400s', 'nix', 'run', '.#fuse-xfstests-validation', '--']
    for value, args in [('', []), (' \t\n ', []), ('generic/009', ['--tests', 'generic/009'])]:
        result = sp.run(['bash', '-s', '--', value], input=fixture + script,
                        text=True, capture_output=True, check=True, timeout=5)
        assert result.stdout.splitlines() == expected + args + ['--output', '/fixture/artifacts/validation.json'], result


def main():
    request([], DEFAULT.split('"')[1], 'generic/001-generic/013')
    request(['--tests', 'generic/009'], 'generic/009', 'generic/009')
    request(['--tests', ' \t generic/009\n shared/001-a  generic/004 '],
            'generic/009 shared/001-a generic/004', 'generic/009-generic/004')
    request(['--tests'], None, diagnostic='requires a row list')
    for blank in ('', ' \t\n '):
        request(['--tests', blank], None, diagnostic='requires at least one xfstests row')
    request(['--tests', 'generic/009 shared/001-a generic/009'], None, diagnostic='duplicate xfstests row')
    for invalid in ('generic/00*', 'generic/9', 'generic//009', '009', 'generic/009,'):
        request(['--tests', invalid], None, diagnostic='invalid xfstests row')
    dispatch()
    print('FUSE host requests: ordered literal rows, invalid-list refusal, and blank dispatch defaults')


if __name__ == '__main__':
    main()
