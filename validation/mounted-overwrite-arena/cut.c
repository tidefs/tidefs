// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define FRAME 4096
#define GRAIN 131072
#define DATA 68157440
#define NORMAL_A 282624
#define NORMAL_B 286720
#define WITNESS 290816

static _Thread_local int cut_sync_fd = -1;
static _Thread_local int cut_before_sync;

static int selected_member(int fd, const char *member)
{
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t size = readlink(link, actual, sizeof actual - 1);
    if (size < 0) return 0;
    actual[size] = '\0';
    return !strcmp(member, actual);
}

static void park(void)
{
    const char *ready = getenv("TIDEFS_ARENA_QA_READY");
    int fd = ready ? open(ready, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600) : -1;
    if (fd < 0 || close(fd)) _exit(191);
    const char *release = getenv("TIDEFS_ARENA_QA_RELEASE");
    if (!release) for (;;) pause();
    while (access(release, F_OK)) nanosleep(&(const struct timespec){ .tv_nsec = 1000000 }, NULL);
}

static int selected_generation(const unsigned char *buf)
{
    const char *wanted = getenv("TIDEFS_ARENA_QA_GENERATION");
    if (!wanted) return 1;
    unsigned long long generation = 0;
    for (int i = 47; i >= 40; --i) generation = (generation << 8) | buf[i];
    return generation == strtoull(wanted, NULL, 10);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(192);
    const char *arm = getenv("TIDEFS_ARENA_QA_ARM");
    const char *member = getenv("TIDEFS_ARENA_QA_MEMBER");
    const char *stage = getenv("TIDEFS_ARENA_QA_STAGE");
    if (count == GRAIN && offset >= DATA && arm && member && stage && !strcmp(stage, "body") &&
        ((const unsigned char *)buf)[0] == 0xc1 && !access(arm, F_OK) && selected_member(fd, member)) park();
    if (offset >= DATA && arm && member && stage && !access(arm, F_OK) && selected_member(fd, member)) {
        if (count == GRAIN && !strcmp(stage, "second-body") && ((const unsigned char *)buf)[0] == 0xc2)
            park();
        if (!strcmp(stage, "short-second") && ((const unsigned char *)buf)[0] == 0xc2) {
            if (count == GRAIN) return real(fd, buf, count / 2, offset);
            if (count == GRAIN / 2) { errno = EIO; return -1; }
        }
    }
    if (count == FRAME && offset == WITNESS && arm && member && stage &&
        !strcmp(stage, "before-witness") && !memcmp(buf, "TIDERNG1", 8) && selected_generation(buf) &&
        !access(arm, F_OK) && selected_member(fd, member)) {
        park();
        const char *fail = getenv("TIDEFS_ARENA_QA_FAIL");
        if (fail && !access(fail, F_OK)) { errno = EIO; return -1; }
    }
    ssize_t written = real(fd, buf, count, offset);
    if (written != FRAME || count != FRAME || !arm || !member || !stage ||
        (offset != WITNESS && offset != NORMAL_A && offset != NORMAL_B) ||
        memcmp(buf, "TIDERNG1", 8) || !selected_generation(buf) || access(arm, F_OK) || !selected_member(fd, member)) return written;
    if ((offset == WITNESS && !strcmp(stage, "witness")) ||
        (offset != WITNESS && !strcmp(stage, "normal-stable"))) cut_sync_fd = fd;
    if ((offset == WITNESS && !strcmp(stage, "witness-sync")) ||
        (offset != WITNESS && !strcmp(stage, "normal-sync"))) {
        cut_sync_fd = fd;
        cut_before_sync = 1;
    }
    // Do not add a barrier here. This cut tests process death, with the
    // kernel retaining the just-written normal copy, not loss of power.
    if (!strcmp(stage, "one-normal") && offset != WITNESS) park();
    return written;
}

int sync_file_range(int fd, off64_t offset, off64_t len, unsigned int flags)
{
    int (*real)(int, off64_t, off64_t, unsigned int) = dlsym(RTLD_NEXT, "sync_file_range");
    if (!real) _exit(194);
    const char *member = getenv("TIDEFS_ARENA_QA_MEMBER");
    const char *log = getenv("TIDEFS_ARENA_QA_WRITEBACK_LOG");
    if (!member || !log || !selected_member(fd, member)) return real(fd, offset, len, flags);
    int out = open(log, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (out < 0 || dprintf(out, "%lld %lld %u\n", (long long)offset, (long long)len, flags) < 0 || close(out))
        _exit(195);
    if (getenv("TIDEFS_ARENA_QA_WRITEBACK_FAIL")) { errno = EIO; return -1; }
    return real(fd, offset, len, flags);
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(193);
    const char *stage = getenv("TIDEFS_ARENA_QA_STAGE");
    const char *member = getenv("TIDEFS_ARENA_QA_MEMBER");
    if (stage && member && !strcmp(stage, "retry-sync") && selected_member(fd, member)) {
        errno = EIO;
        return -1;
    }
    if (fd != cut_sync_fd) return real(fd);
    cut_sync_fd = -1;
    int before = cut_before_sync;
    cut_before_sync = 0;
    if (before) {
        park();
        const char *fail = getenv("TIDEFS_ARENA_QA_FAIL");
        if (fail && !access(fail, F_OK)) { errno = EIO; return -1; }
    }
    int result = real(fd);
    if (!result && !before) park();
    return result;
}
