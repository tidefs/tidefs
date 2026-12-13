# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import os
from pathlib import Path
import select
import signal
import stat
import subprocess
import sys

raw_pid, cli, pool, mount, profile, member = sys.argv[1:]
pid = int(raw_pid)
root = Path(mount)
expected = [cli, 'pool', 'import', pool, '--foreground', '--mountpoint',
            mount, '--coherency', profile, '--devices', member]
with os.fdopen(os.open('/dev/null', os.O_RDONLY), 'rb'):
    owner_fd = os.pidfd_open(pid)
    try:
        ready = select.poll()
        ready.register(owner_fd, select.POLLIN)
        cmdline = Path(f'/proc/{pid}/cmdline').read_bytes().split(b'\0')
        assert cmdline == [os.fsencode(arg) for arg in expected] + [b''] and not ready.poll(0)
        nodes = 0
        for folder, dirs, files in os.walk(root, topdown=False, followlinks=False):
            paths = [Path(folder, name) for name in sorted(files)] + [Path(folder)]
            for path in paths:
                fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                try:
                    mode = os.fstat(fd).st_mode
                    assert stat.S_ISREG(mode) if path != Path(folder) else stat.S_ISDIR(mode)
                    os.fsync(fd)
                    nodes += 1
                finally:
                    os.close(fd)
        assert nodes == 232 and not ready.poll(0), nodes
        print(f'fsync complete: {nodes} nodes', flush=True)
        # Keep the existing pre-fsync roster and add the last observable
        # live owner image. Never read a substituted/carrier-external tree.
        prefix = Path(os.environ['ROW_CASE'])
        helper = Path(__file__).with_name('snapshot-tree.py')
        with (prefix/'warm-after-fsync.tree').open('x') as out:
            subprocess.run([sys.executable, '-I', helper, root/'subdir'], stdout=out, check=True)
        assert not ready.poll(0)
        signal.pidfd_send_signal(owner_fd, signal.SIGKILL)
        assert ready.poll(10000), 'exact owner did not exit after SIGKILL'
        print('owner exited after SIGKILL', flush=True)
    finally:
        os.close(owner_fd)
