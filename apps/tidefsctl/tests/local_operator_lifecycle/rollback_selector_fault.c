/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(80);
    /* Reject the member's live selectors, not prepared records or witnesses. */
    int inventory = getenv("TIDEFS_TEST_ROLLBACK_INVENTORY") != NULL;
    int selected = inventory
        ? count == 88 && (offset == 274432 || offset == 278528) && !memcmp(buf, "TFRAWSEL", 8)
        : count == 80 && (offset == 282624 || offset == 286720);
    if (selected) {
        const char *path = getenv("TIDEFS_TEST_ROLLBACK_MEMBER");
        struct stat target, opened;
        if (path && !stat(path, &target) && !fstat(fd, &opened) &&
            target.st_dev == opened.st_dev && target.st_ino == opened.st_ino) {
            static const char marker[] = "injected mirrored rollback selector EIO\n";
            if (write(STDERR_FILENO, marker, sizeof(marker) - 1) != sizeof(marker) - 1)
                _exit(81);
            errno = EIO;
            return -1;
        }
    }
    return real(fd, buf, count, offset);
}
