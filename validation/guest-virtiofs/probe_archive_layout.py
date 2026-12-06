# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Generated from proofs/virtiofs-probe-initrd/ProbeArchive.v.
FIXED = (("bin", 16877), ("dev", 16877), ("mnt", 16877), ("mod", 16877), ("proc", 16877), ("sys", 16877), ("init", 33261), ("load-virtio", 33188), ("bin/busybox", 33261), ("bin/sh", 41471), ("bin/check-readonly", 33261), ("bin/open-missing", 33261), ("bin/check-seek", 33261), ("bin/check-sync", 33261), ("bin/check-access", 33261), ("bin/check-dirsync", 33261), ("bin/check-listxattr", 33261), ("bin/check-getxattr", 33261), ("bin/check-statfs", 33261))


def header(ino, mode, links, size, namesize):
    return (ino, mode, 0, 0, links, 0, size, 0, 0, 0, 0, namesize, 0)
