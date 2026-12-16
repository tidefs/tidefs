// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <execinfo.h>
#include <stdint.h>
#include <limits.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int target(int fd) {
    const char *path = getenv("TIDEFS_TEST_CUT_CANDIDATE");
    if (!path) return 0;
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    return strcmp(path, actual) == 0;
}

/* Both exact private members and the actual fallback-root selector stack
   must match. These offsets are the raw receipt choice pair and witness. */
static int phase_member(int fd) {
    if (target(fd)) return 1;
    const char *path = getenv("TIDEFS_TEST_CUT_SURVIVOR");
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (!path || n < 0) return 0;
    actual[n] = '\0';
    return strcmp(path, actual) == 0;
}

static int phase_stack(void) {
    const char *binary = getenv("TIDEFS_TEST_CUT_BINARY");
    const char *range = getenv("TIDEFS_TEST_CUT_RANGE");
    unsigned long long low, high;
    if (!binary || !range || sscanf(range, "%llx:%llx", &low, &high) != 2) _exit(197);
    void *frames[48];
    int n = backtrace(frames, sizeof frames / sizeof *frames);
    for (int i = 0; i < n; ++i) {
        Dl_info info;
        if (dladdr(frames[i], &info) && !strcmp(info.dli_fname, binary)) {
            uintptr_t pc = (uintptr_t)frames[i] - (uintptr_t)info.dli_fbase;
            if (low <= pc && pc < high) return 1;
        }
    }
    return 0;
}

static _Atomic int selector_fd = -1;

static void checkpoint(void) {
    const char *path = getenv("TIDEFS_TEST_CUT_READY");
    if (!path) _exit(191);
    int fd = open(path, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (fd < 0 || close(fd)) _exit(192);
    if (kill(getpid(), SIGSTOP)) _exit(193);
    for (;;) pause();
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset) {
    ssize_t (*real_write)(int,const void*,size_t,off64_t) = dlsym(RTLD_NEXT,"pwrite64");
    if (!real_write) _exit(195);
    const char *mode = getenv("TIDEFS_TEST_CUT_MODE");
    if (mode && !strcmp(mode,"blank") && target(fd)) checkpoint();
    if (mode && !strncmp(mode, "selector-", 9) && count == 216
        && (offset == 282624 || offset == 286720 || offset == 290816)
        && phase_member(fd) && phase_stack()) {
        if (!strcmp(mode, "selector-before")) {
            dprintf(STDERR_FILENO, "before first selector write: %lld\n", (long long)offset);
            checkpoint();
        }
        ssize_t result = real_write(fd, buf, count, offset);
        if (result == (ssize_t)count && (offset == 282624 || offset == 286720))
            atomic_store(&selector_fd, fd);
        return result;
    }
    return real_write(fd, buf, count, offset);
}

int fsync(int fd) {
    static _Atomic unsigned int candidate_syncs;
    int (*real_sync)(int) = dlsym(RTLD_NEXT,"fsync");
    if (!real_sync) _exit(196);
    int result = real_sync(fd);
    const char *mode = getenv("TIDEFS_TEST_CUT_MODE");
    /* The prefix fixture has initialized the candidate and is rebuilding
       receipts by this sync. The fresh owner must still report pending. */
    if (!result && mode && !strcmp(mode,"prefix") && target(fd) &&
        atomic_fetch_add(&candidate_syncs, 1) == 15) checkpoint();
    return result;
}

int fdatasync(int fd) {
    int (*real_sync)(int) = dlsym(RTLD_NEXT,"fdatasync");
    if (!real_sync) _exit(198);
    int result = real_sync(fd);
    const char *mode = getenv("TIDEFS_TEST_CUT_MODE");
    if (!result && mode && !strcmp(mode, "selector-after") && atomic_load(&selector_fd) == fd
        && phase_member(fd) && phase_stack()) {
        dprintf(STDERR_FILENO, "after first durable normal selector\n");
        checkpoint();
    }
    return result;
}
