/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int is_target(int fd)
{
    const char *target = getenv("TIDEFS_TEST_CUT_MEMBER");
    char link[64], path[4096];
    if (!target)
        return 0;
    snprintf(link, sizeof(link), "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, path, sizeof(path) - 1);
    if (n < 0)
        return 0;
    path[n] = 0;
    return strcmp(path, target) == 0;
}

static void cut(const char *witness)
{
    ssize_t (*real_write)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (real_write(STDERR_FILENO, witness, strlen(witness)) != (ssize_t)strlen(witness))
        _exit(80);
    raise(SIGKILL);
    _exit(81);
}

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    const char *phase = getenv("TIDEFS_TEST_ZERO_CUT");
    const unsigned char *bytes = buf;
    if (phase && count == (256 << 10) && bytes[0] == 0 && is_target(fd) &&
        lseek(fd, 0, SEEK_CUR) == 0) {
        int (*real_sync)(int) = dlsym(RTLD_NEXT, "fsync");
        size_t prefix = strcmp(phase, "prefix") == 0 ? 8192 : count;
        if (real(fd, buf, prefix) != (ssize_t)prefix || real_sync(fd) != 0)
            _exit(82);
        cut(prefix == count ? "CUT-AFTER-FIRST-PRIMARY-ZERO\n" : "CUT-DURING-FIRST-PRIMARY-ZERO\n");
    }
    return real(fd, buf, count);
}

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    int rc = real(fd);
    unsigned char label[298];
    if (rc != 0 || !is_target(fd) || getenv("TIDEFS_TEST_ZERO_CUT"))
        return rc;
    if (pread(fd, label, sizeof(label), (64 << 20) - (256 << 10)) == sizeof(label)
        && label[297] == 2) {
        cut("CUT-AFTER-BACKUP-SYNC\n");
    }
    return rc;
}
