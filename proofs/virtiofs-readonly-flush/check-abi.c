/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/fuse.h>
#include <stddef.h>
_Static_assert(FUSE_FLUSH == 25, "opcode");
_Static_assert(sizeof(struct fuse_flush_in) == 24, "size");
_Static_assert(offsetof(struct fuse_flush_in, fh) == 0, "handle");
_Static_assert(offsetof(struct fuse_flush_in, unused) == 8, "unused");
_Static_assert(offsetof(struct fuse_flush_in, padding) == 12, "padding");
_Static_assert(offsetof(struct fuse_flush_in, lock_owner) == 16, "lock owner");
