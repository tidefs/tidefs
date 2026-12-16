// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <unistd.h>

static int member(int fd, const char *role)
{
    char comm[16], proc_fd[40], path[PATH_MAX];
    if (prctl(PR_GET_NAME, comm) || strncmp(comm, role, strlen(role))) return -1;
    snprintf(proc_fd, sizeof proc_fd, "/proc/self/fd/%d", fd);
    ssize_t len = readlink(proc_fd, path, sizeof path - 1);
    if (len < 0) return -1;
    path[len] = '\0';
    const char *a = getenv("TIDEFS_TEST_COHORT_A"), *b = getenv("TIDEFS_TEST_COHORT_B");
    const char *c = getenv("TIDEFS_TEST_COHORT_SELECTOR");
    return a && !strcmp(path, a) ? 0 : b && !strcmp(path, b) ? 1 : c && !strcmp(path, c) ? 2 : -1;
}

static void hold(const char *ready_key, const char *release_key)
{
    const char *ready = getenv(ready_key), *release = getenv(release_key);
    int marker = ready ? open(ready, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600) : -1;
    if (marker < 0 || !release || close(marker)) _exit(191);
    const char *limit = getenv("TIDEFS_TEST_COHORT_HOLD_LOOPS");
    const int loops = limit ? atoi(limit) : 800;
    if (loops < 1 || loops > 6000) _exit(190);
    for (int i = 0; i < loops; i++) {
        if (!access(release, F_OK)) return;
        usleep(10000);
    }
    _exit(192);
}

static void record(char lane, int slot, off64_t offset, size_t count, ssize_t got)
{
    const char *name = getenv("TIDEFS_TEST_COHORT_TRACE");
    char row[128];
    int n = snprintf(row, sizeof row, "%c %c %d %d %lld %zu %zd\n", lane,
        'A' + slot, getpid(), gettid(), (long long)offset, count, got);
    int trace = name ? open(name, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600) : -1;
    if (trace < 0 || n <= 0 || (size_t)n >= sizeof row || write(trace, row, n) != n || close(trace)) _exit(193);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(194);
    const char *arm = getenv("TIDEFS_TEST_COHORT_ARM");
    if (arm && count == 216 && (offset == 282624 || offset == 286720)
        && getenv("TIDEFS_TEST_COHORT_SELECTOR_FAULT") && !access(arm, F_OK)
        && member(fd, "tidefs-write-") == 2) {
        record('F', 2, offset, count, 0);
        errno = EIO;
        return -1;
    }
    ssize_t n = real(fd, buf, count, offset);
    int saved = errno;
    if (getenv("TIDEFS_TEST_COHORT_PREFIX") && arm && n >= 140000 && n <= 256 * 1024 + 96 && !access(arm, F_OK)) {
        int slot = member(fd, "tidefs-write-");
        if (slot >= 0) {
            record('P', slot, offset, count, n);
            if (slot == 2)
                hold("TIDEFS_TEST_COHORT_SELECTOR_READY", "TIDEFS_TEST_COHORT_SELECTOR_GO");
            else
                hold(slot == 0 ? "TIDEFS_TEST_COHORT_A_WRITE" : "TIDEFS_TEST_COHORT_B_WRITE",
                     slot == 0 ? "TIDEFS_TEST_COHORT_A_WRITE_RELEASE" : "TIDEFS_TEST_COHORT_B_WRITE_RELEASE");
        }
    }
    if (arm && n == 216 && (offset == 282624 || offset == 286720) && !access(arm, F_OK)) {
        int slot = member(fd, "tidefs-write-");
        if (slot >= 0) {
            static atomic_uint copies[2];
            record('W', slot, offset, count, n);
            if (slot < 2 && ++copies[slot] == 2 && !getenv("TIDEFS_TEST_COHORT_PREFIX")) {
                hold(slot == 0 ? "TIDEFS_TEST_COHORT_A_WRITE" : "TIDEFS_TEST_COHORT_B_WRITE",
                     slot == 0 ? "TIDEFS_TEST_COHORT_A_WRITE_RELEASE" : "TIDEFS_TEST_COHORT_B_WRITE_RELEASE");
            }
        }
    }
    errno = saved;
    return n;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(195);
    ssize_t n = real(fd, buf, count, offset);
    int saved = errno;
    int slot = member(fd, "tidefs-read-");
    if (slot >= 0) {
        record('R', slot, offset, count, n);
        const char *arm = getenv("TIDEFS_TEST_COHORT_ARM");
        int prefix = getenv("TIDEFS_TEST_COHORT_PREFIX") != NULL;
        if (slot == 0 && (prefix ? n == 4096 && arm && !access(arm, F_OK) : n > 8192))
            hold("TIDEFS_TEST_COHORT_A_READ", "TIDEFS_TEST_COHORT_A_READ_RELEASE");
    }
    errno = saved;
    return n;
}
