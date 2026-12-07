/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Compile-only comparison with a modern Linux UAPI, not a driver test. */
#include <linux/fuse.h>
#include <stddef.h>
#define AT(type, field, off) _Static_assert(offsetof(struct type, field) == off, #type "." #field)
#define BYTES(type, n) _Static_assert(sizeof(struct type) == n, #type)
_Static_assert(FUSE_KERNEL_VERSION == 7 && FUSE_INIT == 26, "INIT opcode/major");
BYTES(fuse_in_header, 40); AT(fuse_in_header, len, 0); AT(fuse_in_header, opcode, 4);
AT(fuse_in_header, unique, 8); AT(fuse_in_header, nodeid, 16); AT(fuse_in_header, total_extlen, 36);
BYTES(fuse_init_in, 64); AT(fuse_init_in, major, 0); AT(fuse_init_in, minor, 4);
BYTES(fuse_out_header, 16); AT(fuse_out_header, error, 4); AT(fuse_out_header, unique, 8);
BYTES(fuse_init_out, 64); AT(fuse_init_out, major, 0); AT(fuse_init_out, minor, 4);
AT(fuse_init_out, flags, 12); AT(fuse_init_out, max_write, 20); AT(fuse_init_out, time_gran, 24);
AT(fuse_init_in, flags, 12); AT(fuse_init_out, max_pages, 28); AT(fuse_init_out, flags2, 32);
_Static_assert(FUSE_MAX_PAGES == (1U << 22), "max_pages capability");
_Static_assert(sizeof(((struct fuse_init_out *)0)->max_pages) == 2, "max_pages field width");
