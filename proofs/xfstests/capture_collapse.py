#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Run the generic/012 companion on the same inode as its mount observation."""
import os
import subprocess
import sys
import tempfile

from mount_witness import receipt


def capture(checker, tool, fs, source, target):
    # Keep a link until completion: generic/012 does not require fallocate
    # on an unlinked file. All I/O goes through the descriptor, not this name.
    with tempfile.NamedTemporaryFile(dir=target, prefix='tidefs-collapse-', delete=False) as fixture:
        try:
            receipt(fs, source, target, fd=fixture.fileno())
            sys.stdout.flush()
            tracer = os.path.join(os.path.dirname(checker), 'tidefs-strace')
            return subprocess.run([checker, '--capture-held', tracer, tool, fixture.name], stdin=fixture).returncode
        finally:
            if not os.path.samestat(os.fstat(fixture.fileno()), os.lstat(fixture.name)):
                raise ValueError('fixture name changed; preserving replacement')
            os.unlink(fixture.name)


if __name__ == '__main__':
    try:
        sys.exit(capture(*sys.argv[1:]))
    except (OSError, ValueError) as err:
        sys.exit(f'collapse capture: {err}')
