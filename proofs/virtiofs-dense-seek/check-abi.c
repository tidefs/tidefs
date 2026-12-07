/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <unistd.h>
#include <linux/fuse.h>
#include <stddef.h>
_Static_assert(FUSE_LSEEK == 46 && sizeof(struct fuse_lseek_in) == 24, "LSEEK input");
#define AT(f, o) _Static_assert(offsetof(struct fuse_lseek_in, f) == o, #f)
AT(fh,0); AT(offset,8); AT(whence,16); AT(padding,20);
_Static_assert(sizeof(struct fuse_lseek_out)==8 && offsetof(struct fuse_lseek_out, offset)==0, "LSEEK output");
_Static_assert(SEEK_DATA==3 && SEEK_HOLE==4 && ENXIO==6, "dense seek constants");
