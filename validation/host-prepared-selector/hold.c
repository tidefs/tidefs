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
#include <sys/stat.h>
#include <unistd.h>

static int member_matches(int fd, const char *member) {
    struct stat target, opened;
    return member && !stat(member, &target) && S_ISBLK(target.st_mode) &&
        !fstat(fd, &opened) && S_ISBLK(opened.st_mode) && opened.st_rdev == target.st_rdev;
}

static void hold_owner_prefix(int fd, size_t count) {
    const char *armed = getenv("TIDEFS_TEST_OWNER_PREFIX_ARM");
    if (!armed || count < 140000 || count > 384 * 1024 + 96 || access(armed, F_OK) ||
            !member_matches(fd, getenv("TIDEFS_TEST_SELECTOR_MEMBER"))) return;
    const char *reached = getenv("TIDEFS_TEST_OWNER_PREFIX_HELD");
    const char *release = getenv("TIDEFS_TEST_OWNER_PREFIX_RELEASE");
    if (!reached || !release) _exit(190);
    char thread[16];
    if (prctl(PR_GET_NAME, thread)) _exit(190);
    int marker = open(reached, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (marker < 0 || dprintf(marker, "%zu %s\n", count, thread) < 0 || close(marker)) _exit(190);
    for (int i = 0; access(release, F_OK); i++) {
        if (i == 800) _exit(190);
        usleep(10000);
    }
}

/* Hold before the first normal pwrite or after the second normal pwrite,
 * before the Store can issue its raw fdatasync syscall. */
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(191);
    hold_owner_prefix(fd, count);
    const char *arm = getenv("TIDEFS_TEST_SELECTOR_ARM");
    const int early = getenv("TIDEFS_TEST_SELECTOR_EARLY") != NULL;
    int match = 0;
    if (arm && count == 216 && (offset == 282624 || offset == 286720) && !access(arm, F_OK)) {
        char proc_fd[40], path[PATH_MAX], thread[16];
        snprintf(proc_fd, sizeof proc_fd, "/proc/self/fd/%d", fd);
        ssize_t size = readlink(proc_fd, path, sizeof path - 1);
        if (size >= 0) {
            path[size] = '\0';
            match = !strcmp(path, getenv("TIDEFS_TEST_SELECTOR_MEMBER")) &&
                !prctl(PR_GET_NAME, thread) && !strncmp(thread, "tidefs-write-", 13);
        }
    }
    static atomic_uint copies;
    int hit = match && ++copies == (early ? 1U : 2U);
    ssize_t result = early && hit ? -1 : real(fd, buf, count, offset);
    int saved = errno;
    if (hit && (early || result == 216)) {
        int marker = open(getenv("TIDEFS_TEST_SELECTOR_REACHED"), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (marker < 0 || close(marker)) _exit(192);
        const int limit = getenv("TIDEFS_TEST_SELECTOR_LONG_HOLD") ? 6000 : 1000;
        for (int i = 0; i < limit; i++) {
            if (!access(getenv("TIDEFS_TEST_SELECTOR_RELEASE"), F_OK)) goto settled;
            usleep(10000);
        }
        _exit(193);
    }
settled:
    if (hit && early) return real(fd, buf, count, offset);
    errno = saved;
    return result;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(194);
    ssize_t n = real(fd, buf, count, offset);
    int saved = errno;
    const char *trace = NULL;
    if (member_matches(fd, getenv("TIDEFS_TEST_HOST_READ_PEER"))) {
        trace = getenv("TIDEFS_TEST_HOST_READ_PEER_LOG");
    } else if (getenv("TIDEFS_TEST_HOST_READ_LOG") && member_matches(fd, getenv("TIDEFS_TEST_SELECTOR_MEMBER"))) {
        trace = getenv("TIDEFS_TEST_HOST_READ_LOG");
    }
    char thread[16];
    if (trace && !prctl(PR_GET_NAME, thread) && !strncmp(thread, "tidefs-read-", 12)) {
        int log = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
        if (log < 0 || dprintf(log, "%lld %zu %zd\n", (long long)offset, count, n) < 0 || close(log)) _exit(195);
        const char *held = getenv("TIDEFS_TEST_HOST_READ_HELD");
        const char *release_read = getenv("TIDEFS_TEST_HOST_READ_RELEASE");
        const int match_read = getenv("TIDEFS_TEST_HOST_READ_PAGE_HOLD") ? n == 4096 : n > 8192;
        if (match_read && held && release_read && access(release_read, F_OK)) {
            int marker = open(held, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
            if (marker < 0 || close(marker)) _exit(197);
            for (int i = 0; access(release_read, F_OK); i++) {
                if (i == 1000) _exit(198);
                usleep(10000);
            }
        }
        const char *fault = getenv("TIDEFS_TEST_HOST_READ_FAULT");
        if (n > 8192 && fault) {
            if (!strcmp(fault, "loss")) _exit(196);
            if (!strcmp(fault, "corrupt")) ((unsigned char *)buf)[(size_t)n / 2] ^= 0x80;
        }
    }
    const char *bad_prefix = getenv("TIDEFS_TEST_CORRUPT_PREFIX_READBACK");
    if (bad_prefix && n >= 140000 && n <= 256 * 1024 && !access(bad_prefix, F_OK) &&
            member_matches(fd, getenv("TIDEFS_TEST_SELECTOR_MEMBER"))) {
        int mark = open(getenv("TIDEFS_TEST_PREFIX_READBACK_FAULT_LOG"), O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (mark < 0 || close(mark)) _exit(199);
        ((unsigned char *)buf)[(size_t)n / 2] ^= 0x80;
    }
    const char *owner_trace = getenv("TIDEFS_TEST_HOST_UNIT_OWNER_LOG");
    const char *target_file = getenv("TIDEFS_TEST_HOST_UNIT_OWNER_TARGET");
    char owner_member[PATH_MAX];
    int target_fd = target_file ? open(target_file, O_RDONLY | O_CLOEXEC) : -1;
    ssize_t target_len = -1;
    if (target_fd >= 0) {
        target_len = read(target_fd, owner_member, sizeof owner_member - 1);
        close(target_fd);
    }
    if (owner_trace && target_len > 0) {
        owner_member[target_len] = '\0';
        char proc_fd[40], path[PATH_MAX];
        snprintf(proc_fd, sizeof proc_fd, "/proc/self/fd/%d", fd);
        ssize_t size = readlink(proc_fd, path, sizeof path - 1);
        if (size >= 0) {
            path[size] = '\0';
            if (!strcmp(path, owner_member)) {
                int log = open(owner_trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
                if (log < 0 || dprintf(log, "%lld %zu %zd\n", (long long)offset, count, n) < 0 || close(log)) _exit(199);
            }
        }
    }
    const char *owner_arm = getenv("TIDEFS_TEST_OWNER_READ_ARM");
    const char *owner_reached = getenv("TIDEFS_TEST_OWNER_READ_REACHED");
    const char *owner_count = getenv("TIDEFS_TEST_OWNER_READ_LOG");
    if (owner_arm && owner_reached && owner_count && n >= 131072 && n <= 131328
            && !access(owner_arm, F_OK) && access(owner_reached, F_OK)) {
        char proc_fd[40], path[PATH_MAX];
        snprintf(proc_fd, sizeof proc_fd, "/proc/self/fd/%d", fd);
        ssize_t size = readlink(proc_fd, path, sizeof path - 1);
        if (size >= 0) {
            path[size] = '\0';
            if (!strcmp(path, getenv("TIDEFS_TEST_SELECTOR_MEMBER"))) {
                // The second full-frame observation during this fsync is
                // the other (retained) chunk, before the signer.
                static unsigned observations;
                const unsigned ticket = __atomic_add_fetch(&observations, 1, __ATOMIC_RELAXED);
                const int corrupt = ticket == 2 && getenv("TIDEFS_TEST_OWNER_READ_BAD");
                int log = open(owner_count, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
                if (log < 0 || dprintf(log, "%lld %zd %s\n", (long long)offset, n, corrupt ? "corrupt" : "delay") < 0 || close(log)) _exit(199);
                if (corrupt) ((unsigned char *)buf)[(size_t)n / 2] ^= 0x80;
                else usleep(50000);
            }
        }
    }
    errno = saved;
    return n;
}
