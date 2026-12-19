// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define FRAME 4096
#define NORMAL_A 282624
#define NORMAL_B 286720
#define WITNESS 290816

static _Thread_local int witness_fd = -1;

static _Thread_local unsigned normal_copies;

static uint64_t stamp(void)
{
    struct timespec time;
    if (clock_gettime(CLOCK_MONOTONIC, &time)) _exit(196);
    return (uint64_t)time.tv_sec * 1000000000 + time.tv_nsec;
}

static int selected_member(int fd, const char *member)
{
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t size = readlink(link, actual, sizeof actual - 1);
    if (size < 0) return 0;
    actual[size] = '\0';
    return !strcmp(member, actual);
}

static void park_at(const char *ready)
{
    int fd = ready ? open(ready, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600) : -1;
    if (fd < 0 || close(fd)) _exit(191);
    for (;;) pause();
}

static void wait_release(const char *ready, const char *release)
{
    int fd = open(ready, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (fd < 0 || close(fd)) _exit(191);
    for (unsigned i = 0; i < 10000; i++) {
        if (!access(release, F_OK)) return;
        usleep(1000);
    }
    _exit(194);
}

static void park(void)
{
    const char *release = getenv("TIDEFS_ARENA_QA_RELEASE");
    const char *ready = getenv("TIDEFS_ARENA_QA_READY");
    if (release && *release) wait_release(ready, release);
    else park_at(ready);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(192);
    const char *arm = getenv("TIDEFS_ARENA_QA_ARM");
    const char *member = getenv("TIDEFS_ARENA_QA_MEMBER");
    const char *stage = getenv("TIDEFS_ARENA_QA_STAGE");
    const char *body = getenv("TIDEFS_ARENA_QA_BODY");
    int successor = body && member && count == (128u << 10) && offset >= (65 << 20)
        && ((const unsigned char *)buf)[0] == 0xb7 && selected_member(fd, member);
    if (successor && !strcmp(body, "hold")) park();
    int census = body && !strcmp(body, "census") && member && count == (128u << 10)
        && offset >= (65 << 20) && !memcmp(buf, "NEXTBODY", 8) && selected_member(fd, member);
    uint64_t start = census ? stamp() : 0;
    ssize_t written = real(fd, buf, count, offset);
    if (census && written == (ssize_t)count)
        dprintf(STDERR_FILENO, "BENCH-BODY %u %" PRIu64 " %" PRIu64 "\n",
                ((const unsigned char *)buf)[8], start, stamp());
    if (successor && !strcmp(body, "observe") && written == (ssize_t)count) {
        int ready = open(getenv("TIDEFS_ARENA_QA_READY"), O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
        if (ready < 0 || close(ready)) _exit(195);
    }
    if (written == FRAME && count == FRAME && member && getenv("TIDEFS_ARENA_QA_PHASES") &&
        (offset == NORMAL_A || offset == NORMAL_B) && !memcmp(buf, "TIDERNG1", 8) && selected_member(fd, member))
        normal_copies |= offset == NORMAL_A ? 1u : 2u;
    if (written != FRAME || count != FRAME || !arm || !member || !stage ||
        (offset != WITNESS && offset != NORMAL_A && offset != NORMAL_B) ||
        memcmp(buf, "TIDERNG1", 8) || access(arm, F_OK) || !selected_member(fd, member)) return written;
    if (!strcmp(stage, "witness") && offset == WITNESS) witness_fd = fd;
    // Do not add a barrier here. This cut tests process death, with the
    // kernel retaining the just-written normal copy, not loss of power.
    if (!strcmp(stage, "one-normal") && offset != WITNESS) park();
    return written;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(193);
    const char *member = getenv("TIDEFS_ARENA_QA_MEMBER");
    int census = normal_copies && member && selected_member(fd, member);
    uint64_t start = census ? stamp() : 0;
    int result = real(fd);
    if (census) {
        if (normal_copies != 3 || result) _exit(197);
        normal_copies = 0;
        dprintf(STDERR_FILENO, "BENCH-NORMAL %" PRIu64 " %" PRIu64 "\n", start, stamp());
    }
    if (!result && fd == witness_fd) {
        witness_fd = -1;
        park();
    }
    return result;
}
