/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static int (*next_fsync)(int);
static int (*next_fdatasync)(int);
static ssize_t (*next_pwrite64)(int, const void *, size_t, off64_t);
static char member[4096], entered[4096], release[4096];
static bool fail;
static _Atomic unsigned armed;
static const char marker[] = "tidefs-parked-checkpoint-member-sync";

static void path(char *out, const char *dir, const char *name)
{
    int n = snprintf(out, 4096, "%s/%s", dir, name);
    if (n < 0 || n >= 4096) _exit(80);
}

__attribute__((constructor)) static void setup(void)
{
    const char *dir = getenv("TIDEFS_PARK_DIR");
    const char *result = getenv("TIDEFS_PARK_RESULT");
    next_fsync = dlsym(RTLD_NEXT, "fsync");
    next_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    next_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    if (!next_fsync || !next_fdatasync || !next_pwrite64 || !dir || !result) _exit(81);
    if (strcmp(result, "ok") && strcmp(result, "eio")) _exit(82);
    fail = !strcmp(result, "eio");
    path(member, dir, "device.img");
    path(entered, dir, "entered");
    path(release, dir, "release");
}

static bool is_member(int fd)
{
    int saved = errno;
    struct stat expected, actual;
    bool match = !lstat(member, &expected) && !fstat(fd, &actual) &&
        S_ISREG(expected.st_mode) && actual.st_dev == expected.st_dev && actual.st_ino == expected.st_ino;
    errno = saved;
    return match;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t result = next_pwrite64(fd, buf, count, offset);
    if (result > 0 && !atomic_load(&armed) &&
        memmem(buf, (size_t)result, marker, sizeof marker - 1) && is_member(fd)) {
        atomic_store(&armed, 1);
    }
    return result;
}

static int gate(int fd, int (*sync)(int))
{
    unsigned expected = 1;
    if (atomic_load(&armed) != expected || !is_member(fd) ||
        !atomic_compare_exchange_strong(&armed, &expected, 2)) return sync(fd);
    int signal = open(entered, O_CREAT | O_EXCL | O_CLOEXEC | O_WRONLY, 0600);
    if (signal < 0 || close(signal)) _exit(83);
    const struct timespec delay = { .tv_nsec = 5000000 };
    for (unsigned i = 0; i < 2000; ++i) {
        struct stat st;
        if (!lstat(release, &st) && S_ISREG(st.st_mode)) {
            if (!fail) return sync(fd);
            errno = EIO;
            return -1;
        }
        nanosleep(&delay, NULL);
    }
    _exit(84);
}

int fsync(int fd) { return gate(fd, next_fsync); }
int fdatasync(int fd) { return gate(fd, next_fdatasync); }
