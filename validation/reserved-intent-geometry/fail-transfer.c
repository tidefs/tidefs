/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int armed_member(int fd, const char *fault)
{
    const char *arm = getenv("TIDEFS_QA_INTENT_ARM");
    const char *mode = getenv("TIDEFS_QA_INTENT_FAULT");
    const char *member = getenv("TIDEFS_QA_INTENT_MEMBER");
    struct stat expected, actual;
    return arm && mode && member && !strcmp(mode, fault) &&
        !fstat(fd, &actual) && !stat(member, &expected) &&
        S_ISREG(actual.st_mode) && actual.st_dev == expected.st_dev &&
        actual.st_ino == expected.st_ino && !unlink(arm);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (count == 4096 && armed_member(fd, "short")) {
        fputs("INTENT SHORT PWRITE\n", stderr);
        return real(fd, buf, 1024, offset);
    }
    return real(fd, buf, count, offset);
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (armed_member(fd, "barrier")) {
        fputs("INTENT FDATASYNC EIO\n", stderr);
        errno = EIO;
        return -1;
    }
    return real(fd);
}
