/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);
static struct stat member;
static _Atomic int injected;
static const char marker[] = "s8-raw-member-fail-this-one-append-only";

__attribute__((constructor)) static void setup(void)
{
    const char *path = getenv("S8_FAULT_MEMBER");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    if (!real_pwrite64 || !path || stat(path, &member) || !S_ISREG(member.st_mode))
        _exit(80);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    struct stat target;
    if (!atomic_load(&injected) && memmem(buf, count, marker, sizeof marker - 1) &&
        !fstat(fd, &target) && S_ISREG(target.st_mode) && target.st_dev == member.st_dev &&
        target.st_ino == member.st_ino && !atomic_exchange(&injected, 1)) {
        char line[128];
        int len = snprintf(line, sizeof line, "S8_INJECTED_PWRITE64 offset=%lld count=%zu err=ENOSPC\n",
                           (long long)offset, count);
        if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
            _exit(81);
        errno = ENOSPC;
        return -1;
    }
    return real_pwrite64(fd, buf, count, offset);
}
