/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

static void count(int fd, const char *event)
{
    const char *member = getenv("QA_MEMBER"), *arm = getenv("QA_ARM");
    struct stat expected, actual;
    if (member && arm && !access(arm, F_OK) && !stat(member, &expected) && !fstat(fd, &actual)
        && actual.st_dev == expected.st_dev && actual.st_ino == expected.st_ino)
        fputs(event, stderr);
}

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(191);
    count(fd, "QA_FSYNC\n");
    return real(fd);
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(191);
    count(fd, "QA_FDATASYNC\n");
    return real(fd);
}
