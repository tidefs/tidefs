/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

ssize_t write(int fd, const void *buf, size_t count)
{
    static const char json_prefix[] = "{\n  \"schema_version\":";
    ssize_t (*real_write)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real_write) _exit(191);
    if (getenv("TIDEFS_TEST_CUT_BUNDLE") && fd > STDERR_FILENO && count > 64 &&
        !memcmp(buf, json_prefix, sizeof json_prefix - 1)) {
        ssize_t result = real_write(fd, buf, 64);
        if (result != 64 || raise(SIGSTOP)) _exit(192);
        return result;
    }
    return real_write(fd, buf, count);
}

int fsync(int fd)
{
    int (*real_sync)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real_sync) _exit(193);
    const char *directory = getenv("TIDEFS_TEST_BUNDLE_SYNC_DIRECTORY");
    if (directory) {
        char proc[64], target[PATH_MAX];
        snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
        ssize_t n = readlink(proc, target, sizeof target - 1);
        if (n >= 0 && (size_t)n == strlen(directory) && !memcmp(target, directory, n)) {
            errno = EIO;
            return -1;
        }
    }
    return real_sync(fd);
}
