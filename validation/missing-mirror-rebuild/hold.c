// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Hold the rebuild caller, not the daemon or its FUSE service threads. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int fsync(int fd) {
    static _Atomic unsigned int candidate_syncs;
    int (*real_sync)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real_sync) _exit(191);
    int result = real_sync(fd);
    if (result) return result;
    const char *path = getenv("TIDEFS_TEST_HOLD_CANDIDATE");
    const char *gate = getenv("TIDEFS_TEST_HOLD_FIFO");
    if (!path || !gate) return result;
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return result;
    actual[n] = '\0';
    if (strcmp(path, actual) || atomic_fetch_add(&candidate_syncs, 1) != 15)
        return result;

    /* The FIFO handshake proves the caller reached the hold. Only this
       thread waits for one byte; release neither fsyncs nor writes a member. */
    int handoff = open(gate, O_RDONLY | O_CLOEXEC);
    if (handoff < 0) _exit(192);
    char byte;
    do { n = read(handoff, &byte, 1); } while (n < 0 && errno == EINTR);
    if (n != 1 || byte != 'R' || close(handoff)) _exit(193);
    return result;
}
