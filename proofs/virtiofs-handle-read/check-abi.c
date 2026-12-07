/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/fuse.h>
#include <stddef.h>
_Static_assert(FUSE_READ == 15 && sizeof(struct fuse_read_in) == 40, "plain READ");
#define AT(f, o) _Static_assert(offsetof(struct fuse_read_in, f) == o, #f)
AT(fh,0); AT(offset,8); AT(size,16); AT(read_flags,20); AT(lock_owner,24); AT(flags,32);

_Static_assert(FUSE_READ_LOCKOWNER == 2, "valid lock-owner token");
