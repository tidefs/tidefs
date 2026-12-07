# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Linux control: a second real hard link must not satisfy the one-name plan."""
import os
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

import observe_tmpfile as probe


def main(root):
    with tempfile.TemporaryDirectory(dir=root) as fixture:
        outside = Path(fixture)
        observed = outside / 'observed'
        observed.mkdir()
        alias = outside / 'extra-link'
        real_link = os.link

        def publish_twice(src, dst, **kwargs):
            real_link(src, dst, **kwargs)
            # Keep the observed directory and file bytes unchanged. Both names
            # resolve to the same inode on this filesystem.
            real_link(observed / dst, alias)

        plan = Path(__file__).with_name('tmpfile.trace').read_text().splitlines()
        with patch.object(probe.os, 'link', publish_twice):
            try:
                probe.observe(observed, [line.split() for line in plan])
            except probe.Mismatch as error:
                if 'expected nlink=1, observed 2' not in str(error):
                    raise
                if not alias.samefile(observed / 'published'):
                    raise AssertionError('control did not create an alias')
            else:
                raise AssertionError('two links accepted by the one-name plan')
    print('generic/004: extra hard link outside the observed directory rejected')


if __name__ == '__main__':
    main(sys.argv[1])
