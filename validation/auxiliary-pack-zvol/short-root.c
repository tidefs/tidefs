// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Shorten only the combined backup slot read on the disposable member.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>

ssize_t pread64(int fd, void *buf, size_t count, off64_t at)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *member = getenv("TIDEFS_SHORT_ROOT");
    struct stat st;
    if (member && count == 8192 && fstat(fd, &st) == 0 &&
        at == st.st_size - (1 << 20) + 4096) {
        char link[64], path[PATH_MAX];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        ssize_t len = readlink(link, path, sizeof path - 1);
        if (len >= 0) {
            path[len] = '\0';
            if (strcmp(path, member) == 0)
                count = 4096;
        }
    }
    return real(fd, buf, count, at);
}
