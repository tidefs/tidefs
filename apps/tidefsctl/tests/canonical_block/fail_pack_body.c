// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real_write)(int, const void *, size_t, off64_t) =
        dlsym(RTLD_NEXT, "pwrite64");
    const char *dir = getenv("TIDEFS_TEST_AUX_PACK_DIR");
    const char *marker = getenv("TIDEFS_TEST_AUX_PACK_FAULT");
    if (dir && marker && count == 4096 && offset == 8192) {
        char path[4096], proc[64];
        snprintf(proc, sizeof(proc), "/proc/self/fd/%d", fd);
        ssize_t n = readlink(proc, path, sizeof(path) - 1);
        size_t len = strlen(dir);
        if (n > 0 && (size_t)n > len && !memcmp(path, dir, len) && path[len] == '/') {
            int notice = open(marker, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
            if (notice >= 0) {
                close(notice);
                errno = EIO;
                return -1;
            }
        }
    }
    return real_write(fd, buf, count, offset);
}
