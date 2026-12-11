/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    const char *arm = getenv("TIDEFS_TEST_CHECKPOINT_BARRIER_ARM");
    const char *path = getenv("TIDEFS_TEST_RELOCATION_CEILING_MEMBER");
    struct stat target, opened;
    if (arm && path && !access(arm, F_OK) && !stat(path, &target) &&
        !fstat(fd, &opened) && S_ISBLK(opened.st_mode) &&
        opened.st_rdev == target.st_rdev && !unlink(arm)) {
        fputs("CHECKPOINT PREFIX FDATASYNC EIO\n", stderr);
        errno = EIO;
        return -1;
    }
    return real(fd);
}
