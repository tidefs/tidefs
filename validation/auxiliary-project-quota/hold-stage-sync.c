// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Pause after syncing the first anonymous pack, before the worker can link it.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* Inject only on an unnamed inode in the disposable auxiliary directory. */
static int fail_stage(int fd, const char *phase)
{
    const char *dir = getenv("TIDEFS_TEST_STAGE_DIR");
    const char *gate = getenv("TIDEFS_TEST_STAGE_GATE");
    const char *selected = getenv("TIDEFS_TEST_STAGE_FAIL");
    struct stat st;
    if (!selected || strcmp(selected, phase) || !dir || !gate ||
        access(gate, F_OK) || fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_nlink)
        return 0;
    char proc[64], path[PATH_MAX], record[PATH_MAX];
    snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(proc, path, sizeof path);
    size_t prefix = strlen(dir);
    if (n <= 0 || (size_t)n <= prefix || memcmp(path, dir, prefix) || path[prefix] != '/')
        return 0;
    if (snprintf(record, sizeof record, "%s.failed", gate) >= (int)sizeof record)
        _exit(83);
    int marker = open(record, O_WRONLY | O_CLOEXEC | O_CREAT | O_APPEND, 0600);
    if (marker < 0 || dprintf(marker, "%s %lld\n", phase, (long long)st.st_size) < 0 || close(marker))
        _exit(84);
    errno = EIO;
    return 1;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*write_at)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!write_at)
        _exit(80);
    return fail_stage(fd, "write") ? -1 : write_at(fd, buf, count, offset);
}

int fsync(int fd)
{
    int (*sync)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!sync)
        _exit(80);
    if (getenv("TIDEFS_TEST_STAGE_FAIL"))
        return fail_stage(fd, "sync") ? -1 : sync(fd);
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
