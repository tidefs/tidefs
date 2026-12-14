/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

int fsync(int fd)
{
    int (*real_fsync)(int) = dlsym(RTLD_NEXT, "fsync");
    const char *parent = getenv("TIDEFS_TEST_RECEIVE_PARENT");
    struct stat expected, actual, published;

    /* Fail only the receiver's directory sync after the test name is visible. */
    if (parent && fstat(fd, &actual) == 0 && S_ISDIR(actual.st_mode) &&
        stat(parent, &expected) == 0 && actual.st_dev == expected.st_dev &&
        actual.st_ino == expected.st_ino &&
        fstatat(fd, "received", &published, AT_SYMLINK_NOFOLLOW) == 0 &&
        S_ISDIR(published.st_mode)) {
        static const char witness[] = "test: failed final receive parent sync\n";

        if (write(STDERR_FILENO, witness, sizeof(witness) - 1) != sizeof(witness) - 1)
            _exit(80);
        errno = EIO;
        return -1;
    }
    return real_fsync(fd);
}
