// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Stop at the first directory sync after link. Optionally fail the next body read.
#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

static _Thread_local int fail_readback;

static unsigned linked_packs(const char *dir)
{
    DIR *d = opendir(dir);
    if (!d) _exit(86);
    unsigned packs = 0;
    struct dirent *entry;
    while ((entry = readdir(d)) != NULL) {
        if (strlen(entry->d_name) == 70 && !strcmp(entry->d_name + 64, ".tpack")) packs++;
    }
    if (closedir(d)) _exit(87);
    return packs;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*read_at)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!read_at) _exit(80);
    if (fail_readback && count == 4096 && offset == 4096) {
        const char *dir = getenv("TIDEFS_TEST_LINK_DIR");
        const char *gate = getenv("TIDEFS_TEST_LINK_GATE");
        char proc[64], path[PATH_MAX], fault[PATH_MAX];
        snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
        ssize_t n = readlink(proc, path, sizeof path);
        size_t len = strlen(dir);
        if (n == (ssize_t)(len + 1 + 64 + 6) && !memcmp(path, dir, len) &&
            path[len] == '/' && !memcmp(path + n - 6, ".tpack", 6)) {
            if (snprintf(fault, sizeof fault, "%s/readback-eio", gate) >= (int)sizeof fault)
                _exit(81);
            int notice = open(fault, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
            if (notice < 0 || close(notice)) _exit(83);
            fail_readback = 0;
            errno = EIO;
            return -1;
        }
    }
    return read_at(fd, buf, count, offset);
}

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
    if (getenv("TIDEFS_TEST_TWO_LINKED_PACKS") && linked_packs(dir) != 2) return sync(fd);
    if (snprintf(entered, sizeof entered, "%s/entered", gate) >= (int)sizeof entered ||
        snprintf(release, sizeof release, "%s/release", gate) >= (int)sizeof release) _exit(81);
    int event = open(entered, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (event < 0) {
        if (errno == EEXIST) return sync(fd);
        _exit(82);
    }
    int readback = getenv("TIDEFS_TEST_FAIL_LINK_READBACK") != NULL;
    int pause_only = readback || getenv("TIDEFS_TEST_KEEP_LINK_SYNC") != NULL;
    if (pause_only && sync(fd)) _exit(85);
    if (write(event, "1", 1) != 1 || close(event)) _exit(83);
    for (int i = 0; i < 1500; ++i) {
        if (!access(release, F_OK)) {
            if (pause_only) {
                fail_readback = readback;
                return 0;
            }
            errno = EIO;
            return -1;
        }
        nanosleep(&(const struct timespec){.tv_nsec = 10000000}, NULL);
    }
    _exit(84);
}
