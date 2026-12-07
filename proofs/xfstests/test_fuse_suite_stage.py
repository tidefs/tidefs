# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Exercise the FUSE image builder's suite-copy boundary without Nix or a VM."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def main():
    repo = Path(__file__).resolve().parents[2]
    source = (repo / 'nix/vm/fuse-xfstests-validation.nix').read_text()
    start = source.index('\n', source.index('# ── Copy xfstests lib'))
    end = source.index('# ── Create custom xfstests-check wrapper', start)
    stage = source[start:end].replace("''${", '${')
    setup = 'set -euo pipefail\nensure_run_dir() { mkdir -p "$1"; }\nldd_runtime_paths() { :; }\n'
    if sys.platform == 'darwin':
        # BSD cp spells recursive mode preservation differently. Use a real
        # filesystem collision, not a mock whose status presupposes failure.
        setup += '''cp() {
            if [ "$1" = -R ] && [ "$2" = --preserve=mode ] && [ "$3" = --no-preserve=ownership ]; then
                shift 3; command cp -Rp "$@"
            else command cp "$@"; fi
        }\n'''
    for fault, rows, expected in (
            ('none', 'generic/003 generic/007', 0), ('none', 'generic/007 generic/003', 0),
            ('collision', 'generic/007', 2), ('none', 'generic/008', 0), ('none', 'generic/004', 0),
            ('none','generic/009',0), ('missing mount witness','generic/009',2),
            ('missing extentmap capture','generic/009',2), ('none','generic/012',0), ('missing mount witness','generic/012',2),
            ('missing collapse capture','generic/012',2), ('missing mount witness','generic/008',2), ('missing mount witness','generic/003',2),
            ('missing tracer','generic/008',2), ('missing tracer','generic/012',2), ('missing tracer','generic/007',0),
            ('collision', 'generic/001', 2),
            ('missing helper', 'generic/007', 2), ('non-executable checker', 'generic/007', 2),
            ('empty reference', 'generic/007', 2), ('missing plan', 'generic/007', 2),
            ('missing plan', 'generic/003 generic/007', 2), ('missing plan', 'generic/003', 0),
            ('missing 003 row', 'generic/003', 2), ('missing observer', 'generic/007 generic/003', 2),
            ('missing observer', 'generic/007', 0), ('non-executable atime checker', 'generic/003', 2),
            ('empty observer', 'generic/003', 2), ('empty 003 reference', 'generic/003', 2),
            ('missing plan', 'generic/001', 0), ('missing helper', 'generic/001', 0)):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work); suite = root / 'package'; image = root / 'image'
            dst = image / suite.relative_to(suite.anchor)
            for name in ('check', 'tests/generic/007', 'src/nametest', 'src/tidefs-check-nametest',
                         'tests/generic/007.out', 'tests/generic/007.choices', 'tests/generic/003',
                         'tests/generic/003.out', 'src/tidefs-observe-atime', 'src/tidefs-check-atime',
                         'tests/generic/008', 'tests/generic/008.out', 'src/mount_witness.py', 'src/tidefs-strace', 'src/tidefs-check-zerorange',
                         'tests/generic/009', 'tests/generic/009.out', 'src/tidefs-capture-extentmap', 'src/tidefs-check-extentmap',
                         'tests/generic/012', 'tests/generic/012.out', 'src/tidefs-capture-collapse', 'src/tidefs-check-collapse'):
                path = suite / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('fixture\n'); path.chmod(0o644 if name.endswith(('.out','.choices')) else 0o755)
            if fault == 'collision':
                dst.mkdir(parents=True); (dst / 'src').write_text('not a directory')
            elif fault == 'missing helper': (suite / 'src/nametest').unlink()
            elif fault == 'non-executable checker': (suite / 'src/tidefs-check-nametest').chmod(0o644)
            elif fault == 'empty reference': (suite / 'tests/generic/007.out').write_bytes(b'')
            elif fault == 'missing plan': (suite / 'tests/generic/007.choices').unlink()
            elif fault == 'missing 003 row': (suite / 'tests/generic/003').unlink()
            elif fault == 'missing observer': (suite / 'src/tidefs-observe-atime').unlink()
            elif fault == 'missing extentmap capture': (suite/'src/tidefs-capture-extentmap').unlink()
            elif fault == 'missing collapse capture': (suite/'src/tidefs-capture-collapse').unlink()
            elif fault == 'missing mount witness': (suite/'src/mount_witness.py').unlink()
            elif fault == 'missing tracer': (suite / 'src/tidefs-strace').unlink()
            elif fault == 'non-executable atime checker': (suite / 'src/tidefs-check-atime').chmod(0o644)
            elif fault == 'empty observer': (suite / 'src/tidefs-observe-atime').write_bytes(b'')
            elif fault == 'empty 003 reference': (suite / 'tests/generic/003.out').write_bytes(b'')
            result = subprocess.run(['bash', '-s'], input=setup + stage + '\necho python=$need_python_observer; echo ready-for-archive\n',
                                    env=dict(os.environ, RUN_DIR=str(image), XFSTESTS_LIB=str(suite), TEST_LIST=rows),
                                    capture_output=True, text=True)
            assert (result.returncode, 'ready-for-archive' in result.stdout) == (expected, expected == 0), (fault, rows, result)
            if expected == 0:
                python = bool(set(rows.split()) & {'generic/003','generic/004','generic/008','generic/009','generic/012'})
                assert f'python={int(python)}' in result.stdout.splitlines(), (rows, result.stdout)
            if fault == 'collision':
                assert 'could not stage xfstests package' in result.stderr, result.stderr
            if fault == 'none':
                assert (dst / 'src/nametest').read_bytes() == (suite / 'src/nametest').read_bytes()
    print('FUSE suite staging: complete inputs accepted; copy errors and missing requested inputs refused')


if __name__ == '__main__':
    main()
