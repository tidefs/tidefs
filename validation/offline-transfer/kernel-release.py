# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Read the release from an authenticated Linux x86 bzImage setup header."""

import re
import sys


def kernel_release(image):
    with open(image, 'rb') as f:
        header = f.read(0x212)
        if (len(header) != 0x212 or header[0x1fe:0x200] != b'\x55\xaa'
                or header[0x202:0x206] != b'HdrS'
                or int.from_bytes(header[0x206:0x208], 'little') < 0x200
                or not header[0x211] & 1):
            raise ValueError('not a Linux x86 bzImage header')
        # setup_sects excludes the boot sector; kernel_version is relative
        # to the end of that sector, not the beginning of the file.
        setup_size = 512 * (header[0x1f1] or 4)
        offset = int.from_bytes(header[0x20e:0x210], 'little')
        if not 0x12 <= offset < setup_size:
            raise ValueError('missing or out-of-setup kernel version')
        f.seek(0x200 + offset)
        version, end, _ = f.read(setup_size - offset).partition(b'\0')
        release = version.split(b' ', 1)[0]
        if not end or not re.fullmatch(rb'[0-9][A-Za-z0-9._+\-]{0,63}', release):
            raise ValueError('invalid kernel release string')
        return release.decode('ascii')


if __name__ == '__main__':
    try:
        print(kernel_release(sys.argv[1]))
    except (OSError, ValueError) as error:
        sys.exit(f'{sys.argv[1]}: {error}')
