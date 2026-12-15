/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define RAW_CHOICE_BYTES 216

static int target_member(int fd, const char *path)
{
    struct stat target, opened;
    return path && !stat(path, &target) && !fstat(fd, &opened) &&
        target.st_dev == opened.st_dev && target.st_ino == opened.st_ino;
}

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(80);
    /* Reject the Exported label, not activation or restoration of Active. */
    if (count > 297 && !memcmp(buf, "VBFS", 4) && ((const unsigned char *)buf)[297] == 1 &&
        target_member(fd, getenv("TIDEFS_TEST_EXPORT_LABEL_MEMBER"))) {
        static const char marker[] = "injected mirrored export label EIO\n";
        if (real(STDERR_FILENO, marker, sizeof(marker) - 1) != sizeof(marker) - 1)
            _exit(81);
        errno = EIO;
        return -1;
    }
    return real(fd, buf, count);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(80);
    /* Reject the member's live selectors, not prepared records or witnesses. */
    int inventory = getenv("TIDEFS_TEST_ROLLBACK_INVENTORY") != NULL;
    int selected = inventory
        ? count == 88 && (offset == 274432 || offset == 278528) && !memcmp(buf, "TFRAWSEL", 8)
        : count == RAW_CHOICE_BYTES && (offset == 282624 || offset == 286720);
    if (selected) {
        const char *path = getenv("TIDEFS_TEST_ROLLBACK_MEMBER");
        if (target_member(fd, path)) {
            static const char marker[] = "injected mirrored rollback selector EIO\n";
            if (write(STDERR_FILENO, marker, sizeof(marker) - 1) != sizeof(marker) - 1)
                _exit(81);
            errno = EIO;
            return -1;
        }
    }
    return real(fd, buf, count, offset);
}
