# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
import errno
import hashlib
import os
import signal
import sys
from pathlib import Path

kind, mount, *owner = sys.argv[1:]
root = Path(mount)
assert root.is_mount()
marker = b's8-raw-member-fail-this-one-append-only'
contents = {'guard': hashlib.shake_256(b'guard').digest(4096),
            'fault': marker + hashlib.shake_256(b'fault').digest(4096-len(marker)),
            'next': hashlib.shake_256(b'next').digest(4096)}


def sync(path, flags=os.O_RDONLY):
    fd = os.open(path, flags)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


if kind == 'write':
    (root/'guard').write_bytes(contents['guard'])
    sync(root/'guard')
    sync(root, os.O_RDONLY | os.O_DIRECTORY)
    fd = os.open(root/'fault', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644)
    assert os.write(fd, contents['fault']) == 4096
    try:
        os.close(fd)
    except OSError as e:
        print(f'target close errno={e.errno}', flush=True)
        assert e.errno == errno.EIO
    else:
        raise AssertionError('target close acknowledged a failed raw write')
    assert (root/'fault').read_bytes() == contents['fault']
    (root/'next').write_bytes(contents['next'])
    sync(root/'fault')
    sync(root/'next')
    sync(root, os.O_RDONLY | os.O_DIRECTORY)
    os.kill(int(owner[0]), signal.SIGKILL)
else:
    assert kind == 'verify'
    for i in range(2):
        assert {p.name for p in root.iterdir()} == set(contents)
        for name, data in contents.items():
            p = root/name
            assert p.stat().st_size == len(data)
            assert p.read_bytes() == data
        print(f'pass {i+1}: exact 3 paths and 12288 bytes', flush=True)
