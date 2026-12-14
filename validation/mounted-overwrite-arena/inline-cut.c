// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define IMAGE (4096 + 131072)
#define FIRST ((1 << 20) + 34 * 4096)

static _Thread_local int pair_fd = -1;
static _Thread_local int stable;

static int at_stage(const char *name)
{
    const char *stage = getenv("TIDEFS_INLINE_CUT");
    return stage && !strcmp(stage, name);
}

static int selected(int fd)
{
    const char *member = getenv("TIDEFS_INLINE_MEMBER");
    char path[64], actual[PATH_MAX];
    snprintf(path, sizeof(path), "/proc/self/fd/%d", fd);
    ssize_t size = readlink(path, actual, sizeof(actual) - 1);
    if (!member || size < 0) return 0;
    actual[size] = '\0';
    return !strcmp(member, actual);
}

static void cut(void)
{
    const char *marker = getenv("TIDEFS_INLINE_MARKER");
    int fd = marker ? open(marker, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600) : -1;
    if (fd < 0 || close(fd)) _exit(191);
    for (;;) pause();
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(192);
    if (!selected(fd) || !((offset >= FIRST && offset < FIRST + 2 * IMAGE)))
        return real(fd, buf, count, offset);
    pair_fd = fd;
    if (offset == FIRST && at_stage("before-first")) cut();
    off64_t short_at = at_stage("first-short") ? FIRST :
                       at_stage("second-short") ? FIRST + IMAGE : -1;
    if ((offset == FIRST && at_stage("first-error")) ||
        (offset == FIRST + IMAGE && at_stage("second-error")) ||
        (short_at >= 0 && offset == short_at + IMAGE / 2)) {
        errno = EIO;
        return -1;
    }
    if (offset == short_at && count == IMAGE)
        return real(fd, buf, count / 2, offset);
    ssize_t result = real(fd, buf, count, offset);
    if (result == IMAGE && ((offset == FIRST && at_stage("after-first")) ||
                            (offset == FIRST + IMAGE && at_stage("after-second")))) cut();
    return result;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(193);
    if (fd == pair_fd && at_stage("sync-error")) { errno = EIO; return -1; }
    int result = real(fd);
    if (!result && fd == pair_fd) {
        stable = 1;
        if (at_stage("after-sync")) cut();
    }
    return result;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(194);
    ssize_t result = real(fd, buf, count, offset);
    if (stable && fd == pair_fd && offset == FIRST + IMAGE && result == IMAGE) {
        if (at_stage("readback-cut")) cut();
        if (at_stage("readback-mismatch")) ((unsigned char *)buf)[4096] ^= 1;
    }
    return result;
}
