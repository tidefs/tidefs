// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Pause after syncing the first anonymous pack, before the worker can link it.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

int fsync(int fd)
{
    int (*sync)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!sync)
        _exit(80);
    int result = sync(fd);
    if (result != 0)
        return result;

    const char *dir = getenv("TIDEFS_TEST_STAGE_DIR");
    const char *gate = getenv("TIDEFS_TEST_STAGE_GATE");
    struct stat st;
    if (!dir || !gate || fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_nlink != 0)
        return result;
    char proc[64], path[PATH_MAX];
    snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(proc, path, sizeof path);
    size_t prefix = strlen(dir);
    if (n <= 0 || (size_t)n <= prefix || memcmp(path, dir, prefix) || path[prefix] != '/')
        return result;

    int marker = open(gate, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (marker < 0 || dprintf(marker, "%lld %lld\n", (long long)st.st_size,
                              (long long)st.st_blocks * 512) < 0 || close(marker) != 0)
        _exit(81);
    // Without a release path the process-loss test kills the owner here.
    const char *release = getenv("TIDEFS_TEST_STAGE_RELEASE");
    for (int i = 0; i < 3000; ++i) {
        if (release && access(release, F_OK) == 0)
            return result;
        nanosleep(&(const struct timespec){.tv_nsec = 10000000}, NULL);
    }
    _exit(82);
}
