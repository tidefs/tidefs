// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Fail a header read from the pinned create-time fd, not a foreground read.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t pread64(int fd, void *b, size_t count, off64_t offset)
{
    ssize_t (*read_at)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *gate = getenv("TIDEFS_TEST_HEADER_GATE");
    if (!read_at) _exit(80);
    if (!gate || offset != 0 || count != 4096)
        return read_at(fd, b, count, offset);
    // The pinned descriptor still names the anonymous stage through procfs.
    // Foreground and verification reads reopen the published name instead.
    char descriptor[64], path[PATH_MAX];
    if (snprintf(descriptor, sizeof descriptor, "/proc/self/fd/%d", fd) >= (int)sizeof descriptor)
        _exit(80);
    ssize_t length = readlink(descriptor, path, sizeof path);
    static const char anonymous[] = " (deleted)";
    if (length < (ssize_t)(sizeof anonymous - 1) ||
        memcmp(path + length - (sizeof anonymous - 1), anonymous, sizeof anonymous - 1))
        return read_at(fd, b, count, offset);

    char old[PATH_MAX], attempts[PATH_MAX], release[PATH_MAX];
    if (snprintf(old, sizeof old, "%s/old", gate) >= (int)sizeof old ||
        snprintf(attempts, sizeof attempts, "%s/attempts", gate) >= (int)sizeof attempts ||
        snprintf(release, sizeof release, "%s/release", gate) >= (int)sizeof release) _exit(81);
    struct stat expected, own;
    if (stat(old, &expected) || fstat(fd, &own) || expected.st_dev != own.st_dev ||
        expected.st_ino != own.st_ino || own.st_nlink != 1)
        return read_at(fd, b, count, offset);

    if (!access(release, F_OK)) {
        ssize_t result = read_at(fd, b, count, offset);
        if (result == (ssize_t)count) {
            int log = open(attempts, O_WRONLY | O_CLOEXEC | O_APPEND);
            if (log < 0 || write(log, "READ\n", 5) != 5 || close(log)) _exit(82);
        }
        return result;
    }
    int log = open(attempts, O_WRONLY | O_CLOEXEC | O_CREAT | O_APPEND, 0600);
    if (log < 0 || write(log, "EIO\n", 4) != 4 || close(log)) _exit(83);
    errno = EIO;
    return -1;
}
