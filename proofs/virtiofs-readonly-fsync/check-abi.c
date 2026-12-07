/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/fuse.h>
#include <stddef.h>
_Static_assert(FUSE_FSYNC == 20 && FUSE_FSYNC_FDATASYNC == 1, "file sync opcode and flag");
_Static_assert(sizeof(struct fuse_fsync_in) == 16, "file sync argument");
_Static_assert(offsetof(struct fuse_fsync_in, fh) == 0, "file handle");
_Static_assert(offsetof(struct fuse_fsync_in, fsync_flags) == 8, "flags");
_Static_assert(offsetof(struct fuse_fsync_in, padding) == 12, "padding");
