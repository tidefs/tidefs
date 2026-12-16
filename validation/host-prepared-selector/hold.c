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

/* Hold before the first normal pwrite or after the second normal pwrite,
 * before the Store can issue its raw fdatasync syscall. */
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(191);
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
