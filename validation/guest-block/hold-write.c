/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Pause the guest write, or fail the first sync after its payload was written. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* after-commit is used only for the append-only virtiofs member. */
enum { INITIAL, TRACK_ROOT, PRIMARY_WRITTEN, DONE, TRACK_MEMBER_SYNC };
static _Thread_local int phase, member_fd;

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
    const int failure = getenv("TIDEFS_TEST_GUEST_FAIL_PAYLOAD_SYNC") != NULL;
    const int named = failure || getenv("TIDEFS_TEST_GUEST_NAMED") != NULL;
    if (phase == INITIAL && path && (fifo || failure) &&
        (named ? n >= 64 : n == 4096)) {
        unsigned char cookie[64];
        memset(cookie, 0xcb, sizeof(cookie));
        struct stat target, dest;
        if (memmem(buf, n, cookie, sizeof(cookie)) && stat(path, &target) == 0 &&
            fstat(fd, &dest) == 0 && target.st_dev == dest.st_dev && target.st_ino == dest.st_ino) {
            member_fd = fd;
            if (getenv("TIDEFS_TEST_GUEST_HOLD_AFTER_COMMIT")) {
                phase = TRACK_ROOT;
            } else if (failure) {
                phase = TRACK_MEMBER_SYNC;
            } else {
                phase = DONE;
                hold(fifo, "guest-block hold-member-write");
            }
        }
    }
    ssize_t written = real(fd, buf, n, off);
    if (phase == TRACK_MEMBER_SYNC && fd == member_fd) {
        if (written != (ssize_t)n)
            _exit(85);
        if (dprintf(STDERR_FILENO, "guest-block named payload offset=%lld bytes=%zu\n",
                    (long long)off, n) < 0)
            _exit(84);
    }
    if (phase == TRACK_ROOT && fd == member_fd && (off == 4096 || off == 8192) &&
        n == 4096 && written == 4096 && !memcmp(buf, "TIDEROOT", 8))
        phase = PRIMARY_WRITTEN;
    return written;
}

static int fail_payload_sync(int fd, const char *barrier)
{
    if (phase != TRACK_MEMBER_SYNC || fd != member_fd)
        return 0;
    phase = DONE;
    if (dprintf(STDERR_FILENO, "guest-block fail-member-%s-after-payload\n", barrier) < 0)
        _exit(86);
    errno = EIO;
    return 1;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real)
        _exit(80);
    return fail_payload_sync(fd, "fdatasync") ? -1 : real(fd);
}

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real)
        _exit(80);
    if (fail_payload_sync(fd, "fsync"))
        return -1;
    int rc = real(fd);
    if (rc == 0 && phase == PRIMARY_WRITTEN && fd == member_fd) {
        phase = DONE;
        hold(getenv("TIDEFS_TEST_GUEST_WRITE_GATE"), "guest-virtiofs hold-after-primary-sync");
    }
    return rc;
}
