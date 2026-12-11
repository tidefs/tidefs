// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Hold after the worker's bounded whole-pack read, without changing its bytes.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

ssize_t pread64(int fd, void *b, size_t count, off64_t offset)
{
    ssize_t (*read_at)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *dir = getenv("TIDEFS_TEST_MIRROR_DIR");
    const char *gate = getenv("TIDEFS_TEST_MIRROR_GATE");
    if (!read_at) _exit(80);
    ssize_t n = read_at(fd, b, count, offset);
    if (!dir || !gate || offset != 0 || count != 3 * 4096 || n != (ssize_t)count)
        return n;
    char proc[64], path[PATH_MAX], entered[PATH_MAX], release[PATH_MAX];
    snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
    ssize_t len = readlink(proc, path, sizeof path);
    size_t dir_len = strlen(dir);
    if (len != (ssize_t)(dir_len + 1 + 64 + 6) || memcmp(path, dir, dir_len) ||
        path[dir_len] != '/' || memcmp(path + len - 6, ".tpack", 6))
        return n;
    if (snprintf(entered, sizeof entered, "%s/entered", gate) >= (int)sizeof entered ||
        snprintf(release, sizeof release, "%s/release", gate) >= (int)sizeof release) _exit(81);
    int event = open(entered, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (event < 0) {
        if (access(entered, F_OK) == 0) return n;
        _exit(82);
    }
    if (close(event)) _exit(83);
    for (int i = 0; i < 1500; ++i) {
        if (!access(release, F_OK)) return n;
        nanosleep(&(const struct timespec){.tv_nsec = 10000000}, NULL);
    }
    _exit(84);
}
