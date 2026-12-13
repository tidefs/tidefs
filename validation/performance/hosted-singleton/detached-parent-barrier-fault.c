/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(190);
    const char *arm = getenv("QA_PARENT_ARM");
    if (!arm || access(arm, F_OK)) return real(fd);
    char link[64], path[4096];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t len = readlink(link, path, sizeof path - 1);
    if (len < 0) return real(fd);
    path[len] = '\0';
    if (strcmp(path, getenv("QA_PARENT_MEMBER"))) return real(fd);

    /* Arm while A's worker is still held. Only recognize its fully
     * transferred frame, on the nominated member and at the exact offset. */
    off_t body = strtoll(getenv("QA_PARENT_OFFSET"), NULL, 10);
    const char *size = getenv("QA_PARENT_PAYLOAD_BYTES");
    off_t payload = size ? strtoll(size, NULL, 10) : 128 * 1024;
    if (payload < 4096 || payload > 128 * 1024) _exit(191);
    char trailer[8];
    if (pread(fd, trailer, sizeof trailer, body + 96 + 44 + payload + 16) != sizeof trailer
        || memcmp(trailer, "VLOSINT4", sizeof trailer)) return real(fd);
    int result = real(fd);
    if (result != 0) return result;
    if (unlink(arm)) _exit(191);
    if (!strcmp(getenv("QA_PARENT_MODE"), "parent-cut")) _exit(197);

    off_t offset = body + 96 + 44 + 17;
    unsigned char byte;
    if (pread(fd, &byte, 1, offset) != 1) _exit(191);
    byte ^= 1;
    if (pwrite(fd, &byte, 1, offset) != 1 || real(fd)) _exit(191);
    fputs("QA_PARENT_DAMAGED_AFTER_BARRIER\n", stderr);
    return result;
}
