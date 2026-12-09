/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Compile-only comparison with Linux arm64 UAPI, not the backend host ABI. */
#include <asm/fcntl.h>
_Static_assert(O_LARGEFILE == 131072, "Linux arm64 O_LARGEFILE");
_Static_assert((O_ACCMODE & O_LARGEFILE) == 0, "not an access mode");
_Static_assert((O_TRUNC & O_LARGEFILE) == 0, "not O_TRUNC");
_Static_assert(O_NONBLOCK == 2048, "Linux arm64 O_NONBLOCK");
_Static_assert((O_LARGEFILE | O_NONBLOCK) == 133120, "combined regular-file read flags");
_Static_assert(O_NOFOLLOW == 32768, "Linux arm64 O_NOFOLLOW");
_Static_assert(O_DIRECTORY == 16384, "Linux arm64 O_DIRECTORY");
_Static_assert((O_LARGEFILE | O_NONBLOCK | O_NOFOLLOW) == 165888, "regular-file flag mask");
_Static_assert(O_DSYNC == 4096, "Linux arm64 O_DSYNC");
_Static_assert(O_SYNC == 1052672, "Linux arm64 O_SYNC (includes O_DSYNC)");
_Static_assert((O_SYNC & (O_ACCMODE | O_APPEND | O_TRUNC)) == 0, "sync is not access or mutation");
