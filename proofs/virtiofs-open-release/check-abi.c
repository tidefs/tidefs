/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <linux/fuse.h>
#include <stddef.h>
_Static_assert(FUSE_OPEN==14 && FUSE_RELEASE==18 && FOPEN_DIRECT_IO==1, "opcodes/flag");
_Static_assert(sizeof(struct fuse_open_in)==8 && offsetof(struct fuse_open_in,open_flags)==4, "open input");
_Static_assert(sizeof(struct fuse_open_out)==16 && offsetof(struct fuse_open_out,open_flags)==8, "open reply");
_Static_assert(sizeof(struct fuse_release_in)==24 && offsetof(struct fuse_release_in,flags)==8 && offsetof(struct fuse_release_in,release_flags)==12, "release input");
