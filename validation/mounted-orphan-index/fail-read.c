/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *arm = getenv("TIDEFS_TEST_ORPHAN_ARM");
    const char *member = getenv("TIDEFS_TEST_ORPHAN_MEMBER");
    struct stat target, opened;
    if (arm && member && count > 96 && !access(arm, F_OK) &&
        !stat(member, &target) && !fstat(fd, &opened) &&
        target.st_dev == opened.st_dev && target.st_ino == opened.st_ino) {
        FILE *file = fopen(arm, "r");
        if (file) {
            long long expected;
            int parsed = fscanf(file, "%lld", &expected);
            fclose(file);
            if (parsed == 1 && offset == expected && !unlink(arm)) {
                dprintf(STDERR_FILENO, "orphan index pread EIO at %lld\n", expected);
                errno = EIO;
                return -1;
            }
        }
    }
    return real(fd, buf, count, offset);
}
