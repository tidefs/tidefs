// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

ssize_t read(int fd, void *buf, size_t count)
{
    static ssize_t (*real_read)(int, void *, size_t);
    if (!real_read)
        real_read = dlsym(RTLD_NEXT, "read");

    const char *path = getenv("TIDEFS_TEST_MEMBER");
    const char *offset = getenv("TIDEFS_TEST_LABEL_OFFSET");
    struct stat target, opened;
    if (path && offset && stat(path, &target) == 0 && fstat(fd, &opened) == 0 &&
        target.st_dev == opened.st_dev && target.st_ino == opened.st_ino &&
        lseek(fd, 0, SEEK_CUR) == strtoll(offset, NULL, 10)) {
        static const char marker[] = "injected label read EIO\n";
        (void)write(STDERR_FILENO, marker, sizeof(marker) - 1);
        errno = EIO;
        return -1;
    }
    return real_read(fd, buf, count);
}
