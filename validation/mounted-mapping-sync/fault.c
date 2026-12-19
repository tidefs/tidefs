/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int reject_test_member(int fd, const char *barrier) {
    const char *arm = getenv("TIDEFS_TEST_MMAP_ARM");
    const char *member = getenv("TIDEFS_TEST_MMAP_MEMBER");
    const char *hit = getenv("TIDEFS_TEST_MMAP_HIT");
    if (!arm || !member || !hit || access(arm, F_OK)) return 0;
    char link[64], actual[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    if (strcmp(member, actual)) return 0;
    int log = open(hit, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (log < 0 && errno == EEXIST) return 0;
    if (log < 0 || dprintf(log, "%s on test member\n", barrier) < 0 || close(log)) _exit(191);
    errno = EIO;
    return 1;
}

int fsync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(192);
    return reject_test_member(fd, "fsync") ? -1 : real(fd);
}

int fdatasync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(193);
    return reject_test_member(fd, "fdatasync") ? -1 : real(fd);
}
