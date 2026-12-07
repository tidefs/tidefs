// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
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
