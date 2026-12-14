// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static int fail_claim(const char *path)
{
    const char *claim = getenv("TIDEFS_TEST_IMPORT_CLAIM");
    if (claim == NULL || strcmp(path, claim) != 0)
        return 0;
    errno = EIO;
    return 1;
}

int unlink(const char *path)
{
    if (fail_claim(path))
        return -1;
    return (int)syscall(SYS_unlinkat, AT_FDCWD, path, 0);
}

int unlinkat(int dirfd, const char *path, int flags)
{
    if (fail_claim(path))
        return -1;
    return (int)syscall(SYS_unlinkat, dirfd, path, flags);
}
