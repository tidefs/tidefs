/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    const char *arm = getenv("TIDEFS_TEST_SHORT_INVENTORY_ARM");
    const char *mode = getenv("TIDEFS_TEST_SHORT_INVENTORY_STAGE");
    const char *member = getenv("TIDEFS_TEST_CHECKPOINT_PREDECESSOR_MEMBER");
    struct stat target, opened;
    if (!arm || !mode || !member || count <= 64 || stat(member, &target) ||
        fstat(fd, &opened) || !S_ISBLK(opened.st_mode) || opened.st_rdev != target.st_rdev ||
        offset < 294912 || offset % 4096 ||
        (!memcmp(buf, "TFRAWDES", 8) != !strcmp(mode, "descriptor")) || unlink(arm))
        return real(fd, buf, count, offset);
    ssize_t n = real(fd, buf, 64, offset);
    int saved = errno;
    fprintf(stderr, "SHORT INVENTORY STAGE %s %zd/%zu at %lld\n", mode, n, count, (long long)offset);
    errno = saved;
    return n;
}
