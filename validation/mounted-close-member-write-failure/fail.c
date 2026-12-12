/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);
static ssize_t (*real_pread64)(int, void *, size_t, off64_t);
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);
static struct stat member;
enum fault_mode { WRITE_ERROR, BARRIER_ERROR, TAIL_ERROR, COMPLETE_CUT, TORN_CUT };
static enum fault_mode mode;
static const unsigned char replay_stop[96];
static _Thread_local off64_t append_start;
static _Thread_local size_t append_length;
static _Thread_local bool changed_stop;
enum fault_state { WAITING, APPENDED, INJECTED };
static _Atomic enum fault_state state;
static const char marker[] = "s8-raw-member-fail-this-one-append-only";

__attribute__((constructor)) static void setup(void)
{
    const char *path = getenv("S8_FAULT_MEMBER");
    const char *stage = getenv("S8_FAULT_STAGE");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    real_pread64 = dlsym(RTLD_NEXT, "pread64");
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    if (!real_pwrite64 || !real_pread64 || !real_fsync || !real_fdatasync || !path || !stage ||
        stat(path, &member) || !S_ISREG(member.st_mode))
        _exit(80);
    if (!strcmp(stage, "write")) mode = WRITE_ERROR;
    else if (!strcmp(stage, "barrier")) mode = BARRIER_ERROR;
    else if (!strcmp(stage, "tail")) mode = TAIL_ERROR;
    else if (!strcmp(stage, "complete-cut")) mode = COMPLETE_CUT;
    else if (!strcmp(stage, "torn-cut")) mode = TORN_CUT;
    else _exit(80);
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
    if (target && mode == WRITE_ERROR && atomic_compare_exchange_strong(&state, &expected, INJECTED)) {
        char line[128];
        int len = snprintf(line, sizeof line, "S8_INJECTED_PWRITE64 offset=%lld count=%zu err=ENOSPC\n",
                           (long long)offset, count);
        if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
            _exit(81);
        errno = ENOSPC;
        return -1;
    }
    if (target && (mode == COMPLETE_CUT || mode == TORN_CUT) &&
        atomic_compare_exchange_strong(&state, &expected, INJECTED)) {
        // Force a specific persisted image before losing the owner. This is
        // not an emulation of the device's cache or of atomic sector writes.
        size_t length = mode == COMPLETE_CUT ? count : 4096;
        if (count <= 4096 || real_pwrite64(fd, buf, length, offset) != (ssize_t)length ||
            real_fdatasync(fd))
            _exit(82);
        char line[160];
        int len = snprintf(line, sizeof line, "S8_INJECTED_CLOSE_CUT offset=%lld wrote=%zu requested=%zu\n",
                           (long long)offset, length, count);
        if (len <= 0 || (size_t)len >= sizeof line || write(STDERR_FILENO, line, (size_t)len) != len)
            _exit(81);
        kill(getpid(), SIGKILL);
        _exit(83);
    }
    ssize_t actual = real_pwrite64(fd, buf, count, offset);
    if (target && (mode == BARRIER_ERROR || mode == TAIL_ERROR) && actual >= 0 && (size_t)actual == count &&
        atomic_compare_exchange_strong(&state, &expected, APPENDED) && mode == TAIL_ERROR) {
        if (count < sizeof replay_stop || memcmp((const unsigned char *)buf + count -
                                                  sizeof replay_stop, replay_stop, sizeof replay_stop))
            _exit(82);
        append_start = offset;
        append_length = count;
    }
    return actual;
}

static int change_stop_after_sync(int fd, int (*sync)(int))
{
    int result = sync(fd);
    if (result || !append_length)
        _exit(83);
    off64_t stop = append_start + (off64_t)(append_length - sizeof replay_stop);
    unsigned char seen[sizeof replay_stop];
    if (real_pread64(fd, seen, sizeof seen, stop) != sizeof seen ||
        memcmp(seen, replay_stop, sizeof seen))
        _exit(83);
    // Leave the stop's record magic invalid so replay cannot see a new record.
    const unsigned char changed = 0x80;
    if (real_pwrite64(fd, &changed, 1, stop + (off64_t)sizeof seen - 1) != 1 ||
        real_fdatasync(fd))
        _exit(84);
    changed_stop = true;
    if (dprintf(STDERR_FILENO, "S8_INJECTED_POST_SYNC_STOP offset=%lld\n", (long long)stop) < 0)
        _exit(81);
    return 0;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t actual = real_pread64(fd, buf, count, offset);
    if (changed_stop && offset == append_start && count == append_length && is_member(fd)) {
        if (actual < 0 || (size_t)actual != count || ((unsigned char *)buf)[count - 1] != 0x80)
            _exit(85);
        changed_stop = false;
        if (dprintf(STDERR_FILENO, "S8_OBSERVED_POST_SYNC_RANGE\n") < 0)
            _exit(81);
    }
    return actual;
}

static int member_barrier(int fd, int (*sync)(int), const char *name)
{
    enum fault_state expected = APPENDED;
    if ((mode == TAIL_ERROR && !append_length) ||
        atomic_load(&state) != APPENDED || !is_member(fd) ||
        !atomic_compare_exchange_strong(&state, &expected, INJECTED))
        return sync(fd);
    if (mode == TAIL_ERROR)
        return change_stop_after_sync(fd, sync);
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
