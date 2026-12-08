/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);
static struct stat member;
static bool fail_barrier;
enum fault_state { WAITING, APPENDED, INJECTED };
static _Atomic enum fault_state state;
static const char marker[] = "s8-raw-member-fail-this-one-append-only";

__attribute__((constructor)) static void setup(void)
{
    const char *path = getenv("S8_FAULT_MEMBER");
    const char *stage = getenv("S8_FAULT_STAGE");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    if (!real_pwrite64 || !real_fsync || !real_fdatasync || !path || !stage ||
        stat(path, &member) || !S_ISREG(member.st_mode))
        _exit(80);
    fail_barrier = !strcmp(stage, "barrier");
    if (!fail_barrier && strcmp(stage, "write"))
        _exit(80);
}

static bool is_member(int fd)
{
    struct stat target;
    int saved = errno;
    bool matches = !fstat(fd, &target) && S_ISREG(target.st_mode) &&
        target.st_dev == member.st_dev && target.st_ino == member.st_ino;
    errno = saved;
    return matches;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    bool target = atomic_load(&state) == WAITING &&
        memmem(buf, count, marker, sizeof marker - 1) && is_member(fd);
    enum fault_state expected = WAITING;
    if (target && !fail_barrier && atomic_compare_exchange_strong(&state, &expected, INJECTED)) {
        char line[128];
        int len = snprintf(line, sizeof line, "S8_INJECTED_PWRITE64 offset=%lld count=%zu err=ENOSPC\n",
                           (long long)offset, count);
        if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
            _exit(81);
        errno = ENOSPC;
        return -1;
    }
    ssize_t actual = real_pwrite64(fd, buf, count, offset);
    if (target && fail_barrier && actual >= 0 && (size_t)actual == count)
        atomic_compare_exchange_strong(&state, &expected, APPENDED);
    return actual;
}

static int member_barrier(int fd, int (*sync)(int), const char *name)
{
    enum fault_state expected = APPENDED;
    if (atomic_load(&state) != APPENDED || !is_member(fd) ||
        !atomic_compare_exchange_strong(&state, &expected, INJECTED))
        return sync(fd);
    char line[128];
    int len = snprintf(line, sizeof line,
                       "S8_INJECTED_MEMBER_BARRIER %s after successful member append\n", name);
    if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
        _exit(81);
    errno = EIO;
    return -1;
}

int fsync(int fd) { return member_barrier(fd, real_fsync, "fsync"); }
int fdatasync(int fd) { return member_barrier(fd, real_fdatasync, "fdatasync"); }
