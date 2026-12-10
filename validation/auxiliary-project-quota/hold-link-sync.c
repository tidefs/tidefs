// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Stop after a pack's final link, then fail only its first directory sync.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

int fsync(int fd)
{
    int (*sync)(int) = dlsym(RTLD_NEXT, "fsync");
    const char *dir = getenv("TIDEFS_TEST_LINK_DIR");
    const char *gate = getenv("TIDEFS_TEST_LINK_GATE");
    if (!sync) _exit(80);
    if (!dir || !gate) return sync(fd);
    char proc[64], path[PATH_MAX], entered[PATH_MAX], release[PATH_MAX];
    snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(proc, path, sizeof path);
    if (n < 0 || (size_t)n != strlen(dir) || memcmp(path, dir, (size_t)n))
        return sync(fd);
    if (snprintf(entered, sizeof entered, "%s/entered", gate) >= (int)sizeof entered ||
        snprintf(release, sizeof release, "%s/release", gate) >= (int)sizeof release) _exit(81);
    int event = open(entered, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (event < 0) {
        if (errno == EEXIST) return sync(fd);
        _exit(82);
    }
    if (close(event)) _exit(83);
    for (int i = 0; i < 1500; ++i) {
        if (!access(release, F_OK)) {
            errno = EIO;
            return -1;
        }
        nanosleep(&(const struct timespec){.tv_nsec = 10000000}, NULL);
    }
    _exit(84);
}
