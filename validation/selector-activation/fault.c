/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <execinfo.h>
#include <link.h>
#include <stdint.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define COPY_SIZE 216
#define FIRST_SLOT 282624
#define SECOND_SLOT 286720

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(190);
    const char *arm = getenv("TIDEFS_SELECTOR_QA_ARM");
    if (count != COPY_SIZE || (offset != FIRST_SLOT && offset != SECOND_SLOT) || !arm || access(arm, F_OK))
        return real(fd, buf, count, offset);
    char link[64], path[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t len = readlink(link, path, sizeof path - 1);
    if (len < 0) _exit(191);
    path[len] = '\0';
    if (strcmp(path, getenv("TIDEFS_SELECTOR_QA_MEMBER"))) return real(fd, buf, count, offset);
    const char *mode = getenv("TIDEFS_SELECTOR_QA_MODE");
    static unsigned copies;
    if (++copies == 1 && !strcmp(mode, "cut-first")) _exit(192);
    if (copies == 2 && !strcmp(mode, "cut-second")) _exit(193);
    ssize_t written = real(fd, buf, count, offset);
    if (copies == 2 && !strcmp(mode, "lose-first") && written == COPY_SIZE) {
        off64_t earlier = offset == FIRST_SLOT ? SECOND_SLOT : FIRST_SLOT;
        static const char zero[COPY_SIZE];
        if (real(fd, zero, sizeof zero, earlier) != sizeof zero) _exit(194);
        fputs("QA_LOST_FIRST_SELECTOR\n", stderr);
        /* The caller's actual second-copy barrier still runs. */
    }
    return written;
}

static int main_address(struct dl_phdr_info *info, size_t size, void *arg)
{
    (void)size;
    if (*info->dlpi_name) return 0;
    *(uintptr_t *)arg = info->dlpi_addr;
    return 1;
}

/* Fail a positioned member read only from the scoped final check, not
 * from selector installation, recovery, or any of the earlier reads. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(190);
    const char *arm = getenv("TIDEFS_SELECTOR_QA_ARM");
    const char *mode = getenv("TIDEFS_SELECTOR_QA_MODE");
    if (count != COPY_SIZE || offset != FIRST_SLOT || !mode || strcmp(mode, "scoped-read-error")
        || !arm || access(arm, F_OK))
        return real(fd, buf, count, offset);
    char link[64], path[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t len = readlink(link, path, sizeof path - 1);
    if (len < 0) _exit(191);
    path[len] = '\0';
    if (strcmp(path, getenv("TIDEFS_SELECTOR_QA_MEMBER"))) return real(fd, buf, count, offset);
    uintptr_t base = 0;
    if (!dl_iterate_phdr(main_address, &base)) _exit(195);
    uintptr_t start = strtoull(getenv("TIDEFS_SELECTOR_QA_REUSE_START"), NULL, 16);
    uintptr_t size = strtoull(getenv("TIDEFS_SELECTOR_QA_REUSE_SIZE"), NULL, 16);
    void *stack[32];
    int frames = backtrace(stack, 32);
    for (int i = 1; i < frames; ++i) {
        if ((uintptr_t)stack[i] - 1 - base - start >= size) continue;
        fputs("QA_SCOPED_SELECTOR_READ_ERROR\n", stderr);
        errno = EIO;
        return -1;
    }
    return real(fd, buf, count, offset);
}
