/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* Only the foreground owner on this disposable loop roster loads the
 * shim. Do not disturb data, the first witness or unrelated exports. */
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(79);
    if (offset == 274432 - 1024 && count == 96 && !memcmp(buf, "TFSECEX1", 8)) {
        const char *path = getenv("TIDEFS_WITNESS_DEVICE");
        struct stat target, opened;
        if (!path || stat(path, &target) || fstat(fd, &opened) || !S_ISBLK(target.st_mode))
            _exit(80);
        if (S_ISBLK(opened.st_mode) && opened.st_rdev == target.st_rdev) {
            if (dprintf(STDERR_FILENO, "QA_EC_SECOND_WITNESS_EIO\n") < 0) _exit(81);
            errno = EIO;
            return -1;
        }
    }
    return real(fd, buf, count, offset);
}
