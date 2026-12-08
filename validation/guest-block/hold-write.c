/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Pause the guest's second write before its first member payload write. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t n, off64_t off)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real)
        _exit(80);
    static int held;
    unsigned char cookie[64];
    memset(cookie, 0xcb, sizeof(cookie));
    const char *path = getenv("TIDEFS_TEST_GUEST_MEMBER");
    const char *fifo = getenv("TIDEFS_TEST_GUEST_WRITE_GATE");
    if (!held && path && fifo && n == 4096 && memmem(buf, n, cookie, sizeof(cookie))) {
        struct stat target, dest;
        if (stat(path, &target) == 0 && fstat(fd, &dest) == 0 &&
            target.st_dev == dest.st_dev && target.st_ino == dest.st_ino) {
            held = 1;
            if (dprintf(STDERR_FILENO, "guest-block hold-member-write\n") < 0)
                _exit(81);
            int gate = open(fifo, O_RDONLY | O_CLOEXEC);
            char byte;
            if (gate < 0 || read(gate, &byte, 1) != 1 || byte != 'x' || close(gate) != 0)
                _exit(82);
            if (dprintf(STDERR_FILENO, "guest-block release-member-write\n") < 0)
                _exit(83);
        }
    }
    return real(fd, buf, n, off);
}
