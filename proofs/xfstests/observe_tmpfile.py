#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check generic/004's full-I/O projection in an exclusive Linux scratch directory."""
import argparse
import errno
import os
import sys
from pathlib import Path


PAYLOAD = bytes(k % 251 for k in range(4096))


class Mismatch(Exception):
    """A collected observation differs from the selected model profile."""


def image(data):
    if not data:
        return "empty"
    return "payload" if data == PAYLOAD else "wrong-bytes"


def observe(root, plan):
    if not hasattr(os, "O_TMPFILE"):
        raise SystemExit("O_TMPFILE unavailable on this host; no row was executed")
    if not os.path.isdir("/proc/self/fd"):
        raise SystemExit("procfs descriptor links unavailable; no row was executed")
    name = "published"
    dirfd = os.open(root, os.O_DIRECTORY | os.O_RDONLY)
    fd = None
    identity = None

    def read_view(handle, nlinks):
        st = os.fstat(handle)
        if (st.st_dev, st.st_ino) != identity:
            return "wrong-inode"
        if str(st.st_nlink) != nlinks:
            raise Mismatch(f"expected nlink={nlinks}, observed {st.st_nlink}")
        data = os.pread(handle, len(PAYLOAD) + 1, 0)
        return image(data) if st.st_size == len(data) else "wrong-size"

    try:
        if os.listdir(dirfd):
            raise SystemExit("scratch directory is not empty")
        for action, expected, descriptor, named, nlinks in plan:
            try:
                result = "ok"
                if action.startswith("open-"):
                    mode = {"open-rw": os.O_RDWR, "open-ro": os.O_RDONLY}[action]
                    fd = os.open(".", os.O_TMPFILE | mode, 0o600, dir_fd=dirfd)
                    st = os.fstat(fd)
                    identity = (st.st_dev, st.st_ino)
                elif action == "write":
                    result = str(os.pwrite(fd, PAYLOAD, 0))
                elif action == "read":
                    result = image(os.pread(fd, len(PAYLOAD), 0))
                elif action == "publish":
                    # dst_dir_fd selects linkat, AT_SYMLINK_FOLLOW resolves the
                    # held descriptor via procfs without CAP_DAC_READ_SEARCH.
                    os.link(f"/proc/self/fd/{fd}", name, dst_dir_fd=dirfd, follow_symlinks=True)
                elif action == "close":
                    closing, fd = fd, None
                    os.close(closing)
                elif action == "unlink":
                    os.unlink(name, dir_fd=dirfd)
                else:
                    raise ValueError(f"unknown operation: {action}")
            except OSError as exc:
                result = errno.errorcode.get(exc.errno, str(exc.errno))
            if result != expected:
                raise Mismatch(f"{action}: expected {expected}, observed {result}")
            fd_image = "absent" if fd is None else read_view(fd, nlinks)
            try:
                handle = os.open(name, os.O_RDONLY | os.O_NOFOLLOW, dir_fd=dirfd)
            except FileNotFoundError:
                name_image = "absent"
            else:
                try:
                    name_image = read_view(handle, nlinks)
                finally:
                    os.close(handle)
            if set(os.listdir(dirfd)) != (set() if named == "absent" else {name}):
                raise Mismatch(f"{action}: unexpected directory entries")
            if (fd_image, name_image) != (descriptor, named):
                raise Mismatch(f"{action}: expected views {descriptor}/{named}, "
                                 f"observed {fd_image}/{name_image}")
    finally:
        if fd is not None:
            os.close(fd)
        os.close(dirfd)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scratch", type=Path, help="exclusive, initially empty scratch directory")
    args = parser.parse_args()
    plan = Path(__file__).with_name("tmpfile.trace").read_text().splitlines()
    rows = [line.split() for line in plan]
    if [row[0] for row in rows] != "open-rw write read publish close unlink open-ro".split():
        raise SystemExit("incomplete or reordered tmpfile plan; recheck against the model")
    try:
        observe(args.scratch, rows)
    except Mismatch as exc:
        print(exc, file=sys.stderr)
        raise SystemExit(42)
    print("generic/004 tmpfile projection matched (not an upstream xfstests run)")
