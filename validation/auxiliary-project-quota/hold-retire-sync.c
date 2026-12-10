// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Fail only the tier directory's sync after the registered name is unlinked.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int fsync(int fd)
{
    int (*sync)(int) = dlsym(RTLD_NEXT, "fsync");
    const char *dir = getenv("TIDEFS_TEST_RETIRE_DIR");
    const char *gate = getenv("TIDEFS_TEST_RETIRE_GATE");
    if (!sync) _exit(80);
    if (dir && gate) {
        char proc[64], path[PATH_MAX], old[PATH_MAX], attempts[PATH_MAX], release[PATH_MAX];
        snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
        ssize_t n = readlink(proc, path, sizeof path);
        if (n >= 0 && (size_t)n == strlen(dir) && !memcmp(path, dir, (size_t)n)) {
            if (snprintf(old, sizeof old, "%s/old", gate) >= (int)sizeof old ||
                snprintf(attempts, sizeof attempts, "%s/attempts", gate) >= (int)sizeof attempts ||
                snprintf(release, sizeof release, "%s/release", gate) >= (int)sizeof release) _exit(81);
            n = readlink(old, path, sizeof path - 1);
            if (n > 0) {
                path[n] = '\0';
                if (access(path, F_OK) == -1 && errno == ENOENT && access(release, F_OK) == -1) {
                    int log = open(attempts, O_WRONLY | O_CLOEXEC | O_CREAT | O_APPEND, 0600);
                    if (log < 0 || write(log, "EIO\n", 4) != 4 || close(log)) _exit(82);
                    errno = EIO;
                    return -1;
                }
            }
        }
    }
    return sync(fd);
}
