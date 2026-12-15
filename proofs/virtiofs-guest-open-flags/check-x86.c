/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Compile against the guest UAPI. libc can define O_LARGEFILE as zero. */
#include <asm/fcntl.h>
#include <linux/fuse.h>
_Static_assert(O_LARGEFILE == 32768, "Linux x86-64 O_LARGEFILE");
_Static_assert(!(O_LARGEFILE & (O_ACCMODE | O_APPEND | O_TRUNC | O_DIRECTORY)), "regular modifier");
_Static_assert((O_LARGEFILE | O_DIRECTORY) == 98304, "Linux x86-64 directory open mask");
_Static_assert(FUSE_SYNCFS == 50 && sizeof(struct fuse_syncfs_in) == 8, "SYNCFS");
