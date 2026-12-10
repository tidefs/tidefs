// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int fdatasync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(191);
    int rc = real(fd);
    if (rc) return rc;
    const char *path = getenv("TIDEFS_QA_DAMAGE_MEMBER");
    const char *offset = getenv("TIDEFS_QA_DAMAGE_OFFSET");
    if (!path || !offset) return 0;
    char link[64], actual[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    if (strcmp(path, actual)) return 0;
    off64_t at = strtoll(offset, NULL, 10);
    unsigned char byte;
    if (pread64(fd, &byte, 1, at) != 1) _exit(192);
    byte ^= 1;
    if (pwrite64(fd, &byte, 1, at) != 1) _exit(193);
    return real(fd);
}
