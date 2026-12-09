// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* Test-only: delay delivery of the actual payload pread to its decoder.
 * Match the fixture's distinct 0xcb prefix and the exact selected member
 * inode. Each armed name can block just one read. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(191);
    ssize_t got = real(fd, buf, count, offset);
    if (got < 4096 || memcmp(buf, "\xcb\xcb\xcb\xcb\xcb\xcb\xcb\xcb", 8)) return got;
    const char *dir = getenv("TIDEFS_TEST_WITNESS_GATE");
    if (!dir || strlen(dir) >= PATH_MAX - 16) return got;

    char armed[PATH_MAX], held[PATH_MAX], release[PATH_MAX];
    struct stat expected, actual;
    if (fstat(fd, &actual)) return got;
    for (unsigned slot = 0;; ++slot) {
        if (slot == 2) return got;
        const char *suffix = slot ? "2" : "";
        snprintf(armed, sizeof armed, "%s/armed%s", dir, suffix);
        if (stat(armed, &expected) || expected.st_dev != actual.st_dev ||
            expected.st_ino != actual.st_ino) continue;
        snprintf(held, sizeof held, "%s/held%s", dir, suffix);
        if (!rename(armed, held)) break;
    }

    snprintf(release, sizeof release, "%s/release", dir);
    for (unsigned i = 0; i < 500; ++i) {
        if (!access(release, F_OK)) return got;
        usleep(10000);
    }
    errno = EIO;
    return -1;
}
