// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Count successful member I/O; no timing claim. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static char member[PATH_MAX], temporary[PATH_MAX];
static int output = -1;
static ssize_t (*read_at)(int, void *, size_t, off64_t);
static ssize_t (*write_at)(int, const void *, size_t, off64_t);
static int (*sync_data)(int);
static int (*sync_all)(int);

__attribute__((constructor)) static void setup(void)
{
    const char *path = getenv("TIDEFS_INLINE_COST_MEMBER");
    const char *log = getenv("TIDEFS_INLINE_COST_LOG");
    if (!path || !log || strlen(path) >= sizeof(member)) _exit(80);
    strcpy(member, path);
    if (getenv("TIDEFS_INLINE_COST_SEED")) {
        char *slash = strrchr(path, '/');
        if (!slash || snprintf(temporary, sizeof(temporary), "%.*s/.tmp", (int)(slash - path), path) >= (int)sizeof(temporary)) _exit(81);
    }
    read_at = dlsym(RTLD_NEXT, "pread64");
    write_at = dlsym(RTLD_NEXT, "pwrite64");
    sync_data = dlsym(RTLD_NEXT, "fdatasync");
    sync_all = dlsym(RTLD_NEXT, "fsync");
    output = open(log, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (!read_at || !write_at || !sync_data || !sync_all || output < 0) _exit(82);
}

static int is_member(int fd)
{
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof(link), "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof(actual) - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    return !strcmp(member, actual) ||
           (temporary[0] && !strncmp(temporary, actual, strlen(temporary)));
}

static void record(char op, off64_t at, size_t count)
{
    if (dprintf(output, "%c %lld %zu\n", op, (long long)at, count) < 0) _exit(83);
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t result = read_at(fd, buf, count, offset);
    if (is_member(fd)) {
        if (result != (ssize_t)count) _exit(84);
        record('R', offset, count);
    }
    return result;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t result = write_at(fd, buf, count, offset);
    if (is_member(fd)) {
        if (result != (ssize_t)count) _exit(85);
        record('W', offset, count);
    }
    return result;
}

int fdatasync(int fd)
{
    int result = sync_data(fd);
    if (is_member(fd)) {
        if (result) _exit(86);
        record('S', 0, 0);
    }
    return result;
}

int fsync(int fd)
{
    int result = sync_all(fd);
    if (is_member(fd)) {
        if (result) _exit(87);
        record('F', 0, 0);
    }
    return result;
}
