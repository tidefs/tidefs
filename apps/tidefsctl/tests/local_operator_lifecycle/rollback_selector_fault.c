/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(80);
    /* Reject the member's live receipt selectors, not its prepared witness. */
    if (count == 80 && (offset == 282624 || offset == 286720)) {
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
