// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Hold the rebuild caller, not the daemon or its FUSE service threads. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <stdint.h>
#include <fcntl.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void hold_caller(const char *gate) {
    /* The FIFO handshake proves the caller reached the hold. Only this
       thread waits for one byte; release neither fsyncs nor writes a member. */
    int handoff = open(gate, O_RDONLY | O_CLOEXEC);
    if (handoff < 0) _exit(192);
    char byte;
    ssize_t n;
    do { n = read(handoff, &byte, 1); } while (n < 0 && errno == EINTR);
    if (n != 1 || byte != 'R' || close(handoff)) _exit(193);
}

static int is_member(int fd, const char *path) {
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    return strcmp(path, actual) == 0;
}

/* Trace only the two members, using ranges resolved from the exact debug
   binary. A sync count does not identify a publication phase. */
static int phase_matches(const char *variable) {
    const char *wire = getenv(variable);
    const char *binary = getenv("TIDEFS_TEST_HOLD_PHASE_BINARY");
    if (!wire || !binary) return 0;
    unsigned long long low[2], high[2];
    if (sscanf(wire, "%llx:%llx,%llx:%llx", &low[0], &high[0], &low[1], &high[1]) != 4)
        _exit(194);
    unsigned int matched = (low[1] == high[1]) ? 2 : 0;
    void *frames[48];
    int n = backtrace(frames, sizeof frames / sizeof *frames);
    for (int i = 0; i < n; ++i) {
        Dl_info info;
        if (!dladdr(frames[i], &info) || strcmp(info.dli_fname, binary)) continue;
        uintptr_t pc = (uintptr_t)frames[i] - (uintptr_t)info.dli_fbase;
        for (int j = 0; j < 2; ++j)
            if (low[j] <= pc && pc < high[j]) matched |= 1U << j;
    }
    return matched == 3;
}

static _Atomic unsigned int selector_released;

/* Stop just the exact fallback-root publication caller before the
   witness write. The ordinary dependency-fsync hold is disabled here. */
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset) {
    static _Atomic unsigned int held;
    ssize_t (*real_write)(int,const void*,size_t,off64_t) = dlsym(RTLD_NEXT,"pwrite64");
    if (!real_write) _exit(196);
    const char *path = getenv("TIDEFS_TEST_HOLD_CANDIDATE");
    const char *survivor = getenv("TIDEFS_TEST_HOLD_PHASE_SURVIVOR");
    const char *gate = getenv("TIDEFS_TEST_HOLD_FIFO");
    if (getenv("TIDEFS_TEST_HOLD_SELECTOR") && count == 216 && offset == 290816
        && path && survivor && gate && (is_member(fd, path) || is_member(fd, survivor))
        && !atomic_load(&held) && phase_matches("TIDEFS_TEST_HOLD_PHASE_RANGES") && !atomic_exchange(&held, 1)) {
        dprintf(STDERR_FILENO, "held before fallback receipt selector witness\n");
        hold_caller(gate);
        atomic_store(&selector_released, 1);
    }
    return real_write(fd, buf, count, offset);
}

int fsync(int fd) {
    static _Atomic unsigned int candidate_syncs;
    int (*real_sync)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real_sync) _exit(191);
    int result = real_sync(fd);
    if (result) return result;
    const char *path = getenv("TIDEFS_TEST_HOLD_CANDIDATE");
    const char *gate = getenv("TIDEFS_TEST_HOLD_FIFO");
    const char *survivor = getenv("TIDEFS_TEST_HOLD_PHASE_SURVIVOR");
    if (getenv("TIDEFS_TEST_HOLD_SELECTOR")) {
        static _Atomic unsigned int following_held;
        const char *next = getenv("TIDEFS_TEST_HOLD_NEXT_FIFO");
        if (next && survivor && atomic_load(&selector_released) && !atomic_load(&following_held)
            && is_member(fd, survivor) && phase_matches("TIDEFS_TEST_HOLD_NEXT_RANGES")
            && !atomic_exchange(&following_held, 1)) {
            dprintf(STDERR_FILENO, "held next fallback dependencies after selector release\n");
            hold_caller(next);
        }
        return result;
    }
    if (survivor) {
        static _Atomic unsigned int phase_held;
        if (gate && is_member(fd, survivor) && !atomic_load(&phase_held)
            && phase_matches("TIDEFS_TEST_HOLD_PHASE_RANGES")
            && !atomic_exchange(&phase_held, 1))
            hold_caller(gate);
        return result;
    }
    if (!path || !gate || getenv("TIDEFS_TEST_HOLD_SCAN") || !is_member(fd, path)
        || atomic_fetch_add(&candidate_syncs, 1) != 15) return result;

    hold_caller(gate);
    if (getenv("TIDEFS_TEST_CANDIDATE_SYNC_ERROR")) {
        errno = EIO;
        return -1;
    }
    return result;
}

/* The complete blank scan uses 64 KiB reads. Past 16 MiB this cannot be
   format-header I/O; no bootstrap or label publication has happened yet. */
ssize_t read(int fd, void *buf, size_t count) {
    static _Atomic unsigned int scan_held;
    ssize_t (*real_read)(int, void *, size_t) = dlsym(RTLD_NEXT, "read");
    if (!real_read) _exit(191);
    ssize_t result = real_read(fd, buf, count);
    if (result != 65536 || count != 65536 || !getenv("TIDEFS_TEST_HOLD_SCAN")) return result;
    const char *path = getenv("TIDEFS_TEST_HOLD_CANDIDATE");
    const char *gate = getenv("TIDEFS_TEST_HOLD_FIFO");
    if (path && gate && is_member(fd, path) && lseek(fd, 0, SEEK_CUR) >= 16 * 1024 * 1024
        && !atomic_exchange(&scan_held, 1))
        hold_caller(gate);
    return result;
}
