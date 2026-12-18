/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    const char *member = getenv("QA_HELD_MEMBER"), *arm = getenv("QA_ARM"),
        *trace = getenv("QA_PROVIDER_TRACE"), *cut = getenv("QA_SHORT");
    struct stat expected, actual;
    if (!member || !arm || !trace || offset < 294912 || fstat(fd, &actual) != 0)
        return real(fd, buf, count, offset);
    char path[64], name[16] = {0};
    snprintf(path, sizeof(path), "/proc/self/fd/%d", fd);
    if (prctl(PR_GET_NAME, name) != 0 || strncmp(name, "tidefs-write-", 13) != 0)
        return real(fd, buf, count, offset);
    char target[4096];
    ssize_t n = readlink(path, target, sizeof(target) - 1);
    if (n < 0)
        return real(fd, buf, count, offset);
    target[n] = '\0';
    int out = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (out < 0)
        _exit(70);
    dprintf(out, "enter %ld %lld %zu %s\n", syscall(SYS_gettid), (long long)offset, count, target);
    close(out);
    if (stat(member, &expected) == 0 && expected.st_dev == actual.st_dev
        && expected.st_ino == actual.st_ino && unlink(arm) == 0) {
        char entered[4096], release[4096];
        if (snprintf(entered, sizeof(entered), "%s.entered", arm) >= (int)sizeof(entered)
            || snprintf(release, sizeof(release), "%s.release", arm) >= (int)sizeof(release))
            _exit(70);
        int mark = open(entered, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (mark < 0)
            _exit(70);
        close(mark);
        if (cut)
            return real(fd, buf, count > 1057 ? 1057 : 1, offset);
        for (unsigned i = 0; access(release, F_OK) != 0; ++i) {
            if (i == 2000) {
                errno = EIO;
                return -1;
            }
            usleep(10000);
        }
    }
    return real(fd, buf, count, offset);
}

/* Witness each physical read from the separate shared READ process. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *member = getenv("QA_HELD_MEMBER"), *trace = getenv("QA_READ_TRACE");
    char name[16] = {0};
    struct stat expected, actual;
    if (member && trace && prctl(PR_GET_NAME, name) == 0
        && strncmp(name, "tidefs-read-", 12) == 0 && stat(member, &expected) == 0
        && fstat(fd, &actual) == 0 && actual.st_ino == expected.st_ino && actual.st_dev == expected.st_dev) {
        int out = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
        if (out < 0)
            _exit(70);
        dprintf(out, "read %ld %lld %zu\n", syscall(SYS_gettid), (long long)offset, count);
        close(out);
        const char *arm = getenv("QA_READ_ARM");
        if (arm && unlink(arm) == 0) {
            char entered[4096];
            if (snprintf(entered, sizeof(entered), "%s.entered", arm) >= (int)sizeof(entered))
                _exit(70);
            out = open(entered, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
            if (out < 0)
                _exit(70);
            close(out);
            // The loss arm kills this provider while inside the first pread.
            sleep(20);
        }
    }
    return real(fd, buf, count, offset);
}
