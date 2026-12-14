/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

/* Fail a read containing the marked short-tail payload, not a FUSE request
 * or unrelated Pool I/O. The read has not modified the backing member. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(195);
    ssize_t result = real(fd, buf, count, offset);
    const char *arm = getenv("TIDEFS_TEST_ALLOCATE_ARM");
    const char *hit = getenv("TIDEFS_TEST_ALLOCATE_HIT");
    static const char witness[] = "tidefs:allocate:short-tail-rewrite-witness";
    if (result > 0 && arm && hit && !access(arm, F_OK) &&
        memmem(buf, result, witness, sizeof(witness) - 1)) {
        int marker = open(hit, O_WRONLY | O_CREAT | O_CLOEXEC, 0600);
        if (marker < 0 || close(marker)) _exit(196);
        errno = EIO;
        return -1;
    }
    return result;
}

/* Refuse the copy's zeroed image, not a preliminary resize that still
 * contains the original second page. */
static int fail_hole_copy(const void *buf, size_t count)
{
    static const char witness[] = "tidefs:partial-hole-copy:retained-prefix";
    const char *arm = getenv("TIDEFS_TEST_HOLE_COPY_ARM");
    const char *hit = getenv("TIDEFS_TEST_HOLE_COPY_HIT");
    if (!arm || !hit || access(arm, F_OK) || count < 8192) return 0;
    const unsigned char *start = buf;
    const unsigned char *bytes = memmem(start, count, witness, sizeof(witness) - 1);
    if (!bytes || count - (size_t)(bytes - start) < 8192) return 0;
    for (size_t i = 4096; i < 8192; ++i) {
        if (bytes[i] != 0) return 0;
    }
    int marker = open(hit, O_WRONLY | O_CREAT | O_CLOEXEC, 0600);
    if (marker < 0 || close(marker)) _exit(196);
    errno = EIO;
    return 1;
}

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(195);
    if (fail_hole_copy(buf, count)) return -1;
    return real(fd, buf, count);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(195);
    if (fail_hole_copy(buf, count)) return -1;
    return real(fd, buf, count, offset);
}
