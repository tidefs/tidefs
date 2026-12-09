/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Pause the second guest write before its payload or after its primary sync. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* after-commit is used only for the append-only virtiofs member. */
static int phase, member_fd;

static void hold(const char *fifo, const char *marker)
{
    if (dprintf(STDERR_FILENO, "%s\n", marker) < 0)
        _exit(81);
    int gate = open(fifo, O_RDONLY | O_CLOEXEC);
    char byte;
    if (gate < 0 || read(gate, &byte, 1) != 1 || byte != 'x' || close(gate) != 0)
        _exit(82);
    if (dprintf(STDERR_FILENO, "guest-block release-member-write\n") < 0)
        _exit(83);
}

ssize_t pwrite64(int fd, const void *buf, size_t n, off64_t off)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real)
        _exit(80);
    const char *path = getenv("TIDEFS_TEST_GUEST_MEMBER");
    const char *fifo = getenv("TIDEFS_TEST_GUEST_WRITE_GATE");
    if (!phase && path && fifo && n == 4096) {
        unsigned char cookie[64];
        memset(cookie, 0xcb, sizeof(cookie));
        struct stat target, dest;
        if (memmem(buf, n, cookie, sizeof(cookie)) && stat(path, &target) == 0 &&
            fstat(fd, &dest) == 0 && target.st_dev == dest.st_dev && target.st_ino == dest.st_ino) {
            member_fd = fd;
            if (getenv("TIDEFS_TEST_GUEST_HOLD_AFTER_COMMIT")) {
                phase = 1;
            } else {
                phase = 3;
                hold(fifo, "guest-block hold-member-write");
            }
        }
    }
    ssize_t written = real(fd, buf, n, off);
    if (phase == 1 && fd == member_fd && (off == 4096 || off == 8192) &&
        n == 4096 && written == 4096 && !memcmp(buf, "TIDEROOT", 8))
        phase = 2;
    return written;
}

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real)
        _exit(80);
    int rc = real(fd);
    if (rc == 0 && phase == 2 && fd == member_fd) {
        phase = 3;
        hold(getenv("TIDEFS_TEST_GUEST_WRITE_GATE"), "guest-virtiofs hold-after-primary-sync");
    }
    return rc;
}
