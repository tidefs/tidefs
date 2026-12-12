// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Hold a completed pread of the disposable member, only in its pack worker.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*read_at)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!read_at)
        _exit(80);
    ssize_t result = read_at(fd, buf, count, offset);
    int saved = errno;
    const char *member = getenv("TIDEFS_TEST_SOURCE_MEMBER");
    const char *gate = getenv("TIDEFS_TEST_SOURCE_GATE");
    const char *trial = getenv("TIDEFS_TEST_SOURCE_TRIAL");
    char thread[16] = {0};
    struct stat expected, actual;
    if (result != 4096 || !member || !gate || !trial || prctl(PR_GET_NAME, thread) ||
        strcmp(thread, "tidefs-pack-cop") || stat(member, &expected) || fstat(fd, &actual) ||
        expected.st_dev != actual.st_dev || expected.st_ino != actual.st_ino) {
        errno = saved;
        return result;
    }
    char armed[4096], ready[4096], resume[4096];
    if (snprintf(armed, sizeof armed, "%s.armed", gate) >= (int)sizeof armed)
        _exit(81);
    if (access(armed, F_OK) != 0) {
        errno = saved;
        return result;
    }
    unsigned phases = !strcmp(trial, "source-hold-control") ? 1 : 2;
    for (unsigned phase = 1; phase <= phases; ++phase) {
        if (snprintf(ready, sizeof ready, "%s.%u.ready", gate, phase) >= (int)sizeof ready ||
            snprintf(resume, sizeof resume, "%s.%u.resume", gate, phase) >= (int)sizeof resume)
            _exit(81);
        int marker = open(ready, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
        if (marker < 0 && errno == EEXIST)
            continue;
        if (marker < 0 || close(marker))
            _exit(82);
        for (unsigned i = 0; access(resume, F_OK) != 0; ++i) {
            if (i == 2000)
                _exit(83);
            nanosleep(&(const struct timespec){ .tv_nsec = 10000000 }, NULL);
        }
        if (phase == 1 && (!strcmp(trial, "source-hold-stale-eio") ||
                           !strcmp(trial, "source-hold-retained-eio"))) {
            errno = EIO;
            return -1;
        }
        break;
    }
    errno = saved;
    return result;
}
