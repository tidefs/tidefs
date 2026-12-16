// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* The child calls real Pool selection. Hold after exactly N normal copies
 * have entered the OS, while their selector barrier has not returned. */
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(191);
    const char *member = getenv("TIDEFS_TEST_COW_MEMBER");
    const char *target = getenv("TIDEFS_TEST_COW_CUT");
    const char *marker = getenv("TIDEFS_TEST_COW_READY");
    if (!member || !target || !marker || !*target || count != 216 ||
            (offset != 282624 && offset != 286720))
        return real(fd, buf, count, offset);
    char link[40], path[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t len = readlink(link, path, sizeof path - 1);
    if (len < 0) return real(fd, buf, count, offset);
    path[len] = '\0';
    if (strcmp(path, member)) return real(fd, buf, count, offset);
    const int copies = *target - '0';
    if (target[1] || copies < 0 || copies > 2) _exit(192);
    static int normal;
    ++normal;
    ssize_t saved = -1;
    if (copies != 0) saved = real(fd, buf, count, offset);
    if ((copies == 0 && normal == 1) || (copies == normal && saved == 216)) {
        int ready = open(marker, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (ready < 0 || close(ready)) _exit(193);
        for (int attempt = 0; attempt < 600; ++attempt) usleep(10000);
        _exit(194);
    }
    if (copies == 0) _exit(195);
    return saved;
}
