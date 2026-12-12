/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* Inject once, on the full readback after the matching coalesced append
 * has returned from a member barrier. Use only in the disposable owner. */
static struct stat member;
static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);
static ssize_t (*real_pread64)(int, void *, size_t, off64_t);
static int (*real_fdatasync)(int);
static __thread struct {
    enum { WAITING, WRITTEN, SYNCED, FAILED } phase;
    off64_t offset;
    size_t count;
} batch;

__attribute__((constructor)) static void init(void) {
    const char *path = getenv("TIDEFS_QA_UNIT_MEMBER");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    real_pread64 = dlsym(RTLD_NEXT, "pread64");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    if (!real_pwrite64 || !real_pread64 || !real_fdatasync)
        _exit(191);
    if (path && (stat(path, &member) || !S_ISREG(member.st_mode) ||
                 member.st_size != (128 << 20)))
        _exit(192);
}

static int is_member(int fd) {
    struct stat s;
    return member.st_ino && !fstat(fd, &s) && s.st_dev == member.st_dev && s.st_ino == member.st_ino;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t off) {
    ssize_t result = real_pwrite64(fd, buf, count, off);
    int saved = errno;
    if (result > 0 && (size_t)result == count && count >= (1 << 20) && count < (2 << 20) &&
        batch.phase == WAITING && is_member(fd)) {
        const char *p = buf;
        size_t left = count;
        while (left >= 44 && (p = memmem(p, left - 36, "VFSCMAN2", 8))) {
            if (!memcmp(p + 40, "NIT2", 4)) {
                batch.offset = off;
                batch.count = count;
                batch.phase = WRITTEN;
                break;
            }
            ++p;
            left = count - (size_t)(p - (const char *)buf);
        }
    }
    errno = saved;
    return result;
}

int fdatasync(int fd) {
    int result = real_fdatasync(fd);
    int saved = errno;
    if (!result && batch.phase == WRITTEN && is_member(fd))
        batch.phase = SYNCED;
    errno = saved;
    return result;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t off) {
    if (batch.phase == SYNCED && off == batch.offset && count == batch.count && is_member(fd)) {
        static const char message[] = "unit-readback-fault after member fdatasync\n";
        batch.phase = FAILED;
        if (write(STDERR_FILENO, message, sizeof(message) - 1) != sizeof(message) - 1)
            _exit(193);
        errno = EIO;
        return -1;
    }
    return real_pread64(fd, buf, count, off);
}
