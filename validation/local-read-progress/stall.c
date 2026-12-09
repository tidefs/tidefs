// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <unistd.h>

/* A test-only gate before the real member sync. Do not stop the process:
 * requests on other FUSE sessions and the owner workers stay runnable. */
static int stall_member(int fd, int second_gate) {
    static atomic_flag taken[2] = {ATOMIC_FLAG_INIT, ATOMIC_FLAG_INIT};
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    const char *arm = getenv(second_gate ? "TIDEFS_TEST_SYNC_ARM" : "TIDEFS_TEST_STALL_ARM");
    const char *ready = getenv(second_gate ? "TIDEFS_TEST_SYNC_READY" : "TIDEFS_TEST_STALL_READY");
    const char *release = getenv(second_gate ? "TIDEFS_TEST_SYNC_RELEASE" : "TIDEFS_TEST_STALL_RELEASE");
    if (!member || !arm || !ready || !release || access(arm, F_OK)) return 0;
    const char *worker = getenv("TIDEFS_TEST_STALL_WORKER");
    if (worker) {
        char name[16];
        if (prctl(PR_GET_NAME, name) || strncmp(worker, name, strlen(worker))) return 0;
    }

    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    if (strcmp(member, actual) || atomic_flag_test_and_set(&taken[second_gate])) return 0;

    int gate = open(release, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    int marker = open(ready, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (gate < 0 || marker < 0 || close(marker)) _exit(191);
    struct pollfd wait = {.fd = gate, .events = POLLIN};
    int result;
    do { result = poll(&wait, 1, 15000); } while (result < 0 && errno == EINTR);
    char byte;
    if (result != 1 || read(gate, &byte, 1) != 1 || close(gate)) _exit(192);
    if (byte == 'e' && getenv("TIDEFS_TEST_STALL_FAIL_SYNC")) return 1;
    if (byte != 'g') _exit(192);
    return 0;
}

/* A normal manifested chunk is 128 KiB. Ignore the header, receipt and
 * manifest reads, and hold the first sizeable payload pread instead. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(195);
    const char *minimum = getenv("TIDEFS_TEST_STALL_READ_MIN");
    size_t min_read = minimum ? strtoul(minimum, NULL, 10) : 128 * 1024;
    if (getenv("TIDEFS_TEST_STALL_READ") && count >= min_read && stall_member(fd, 0)) _exit(196);
    return real(fd, buf, count, offset);
}

int fsync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(193);
    if (stall_member(fd, getenv("TIDEFS_TEST_STALL_READ") != NULL)) {
        errno = EIO;
        return -1;
    }
    return real(fd);
}

int fdatasync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(194);
    if (stall_member(fd, getenv("TIDEFS_TEST_STALL_READ") != NULL)) {
        errno = EIO;
        return -1;
    }
    return real(fd);
}
