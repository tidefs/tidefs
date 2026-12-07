/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_ZERORANGE_IDENTITY_H
#define TIDEFS_ZERORANGE_IDENTITY_H

#include <sys/stat.h>

/* OCaml's Unix.LargeFile widens st_size, but not st_ino or st_dev. */
static inline int same_file_id(const struct stat *a, const struct stat *b)
{
	return a->st_dev == b->st_dev && a->st_ino == b->st_ino;
}

#endif
