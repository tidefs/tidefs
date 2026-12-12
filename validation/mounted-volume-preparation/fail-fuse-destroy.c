// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <linux/fuse.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static _Thread_local int destroying;
static int points_to(int fd, const char *path)
{
    char link[64], actual[4096];
    if (!path) return 0;
    int n = snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    if (n < 0 || (size_t)n >= sizeof link) return 0;
    ssize_t len = readlink(link, actual, sizeof actual - 1);
    if (len < 0) return 0;
    actual[len] = '\0';
    return !strcmp(path, actual);
}
ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t (*real)(int, void *, size_t) = dlsym(RTLD_NEXT, "read");
    if (!real) _exit(191);
    ssize_t result = real(fd, buf, count);
    if (getenv("TIDEFS_TEST_DESTROY_ARM") && !destroying) {
        int saved = errno;
        struct fuse_in_header header;
        int destroy = result < 0 && saved == ENODEV;
        if (result >= (ssize_t)sizeof header) {
            memcpy(&header, buf, sizeof header);
            destroy = header.opcode == FUSE_DESTROY;
        }
        if (destroy && points_to(fd, "/dev/fuse")) destroying = 1;
        errno = saved;
    }
    return result;
}
static int fault(int fd)
{
    const char *arm = getenv("TIDEFS_TEST_DESTROY_ARM");
    if (!destroying || !arm || !points_to(fd, getenv("TIDEFS_TEST_DESTROY_MEMBER"))) return 0;
    if (unlink(arm) != 0) return 0;
    static const char msg[] = "QA: FUSE destroy member sync returned EIO\n";
    if (write(STDERR_FILENO, msg, sizeof msg - 1) != sizeof msg - 1) _exit(192);
    errno = EIO;
    return 1;
}
int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(193);
    return fault(fd) ? -1 : real(fd);
}
int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(194);
    return fault(fd) ? -1 : real(fd);
}
