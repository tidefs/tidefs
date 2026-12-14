// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Delay the return from one real sync on the test's member after it is armed.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#ifndef TIDEFS_TEST_SNAPSHOT_DELAY_MS
#define TIDEFS_TEST_SNAPSHOT_DELAY_MS 1500
#endif

int fdatasync(int fd)
{
    int (*sync)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!sync)
        _exit(80);
    int result = sync(fd);
    const char *member = getenv("TIDEFS_TEST_SNAPSHOT_MEMBER");
    const char *arm = getenv("TIDEFS_TEST_SNAPSHOT_DELAY_ARM");
    const char *marker = getenv("TIDEFS_TEST_SNAPSHOT_DELAY_MARKER");
    struct stat expected, actual;
    if (result != 0 || !member || !arm || !marker || stat(member, &expected) ||
        fstat(fd, &actual) || actual.st_dev != expected.st_dev ||
        actual.st_ino != expected.st_ino || unlink(arm))
        return result;

    int proof = open(marker, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (proof < 0 || close(proof))
        _exit(81);
    struct timespec delay = {
        TIDEFS_TEST_SNAPSHOT_DELAY_MS / 1000,
        (TIDEFS_TEST_SNAPSHOT_DELAY_MS % 1000) * 1000000L,
    };
    while (nanosleep(&delay, &delay))
        if (errno != EINTR)
            _exit(82);
    return result;
}
