/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Local voter test only. Cut journal publication or hold member apply
 * after the selected sync succeeds but before returning to the voter. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

int fsync(int fd)
{
    int (*sync_fd)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!sync_fd)
        _exit(80);
    int rc = sync_fd(fd);
    int saved = errno;
    const char *arm = getenv("TIDEFS_TEST_CUT_ARM");
    const char *path = getenv("TIDEFS_TEST_CUT_TARGET");
    if (!rc && arm && path && access(arm, F_OK) == 0) {
        struct stat target, current;
        if (fstat(fd, &current))
            _exit(81);
        if (stat(path, &target) == 0 && current.st_dev == target.st_dev &&
            current.st_ino == target.st_ino) {
            const char *held = getenv("TIDEFS_TEST_APPLY_HELD");
            if (!held)
                _exit(84);
            int mark = open(held, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
            if (mark < 0 || close(mark))
                _exit(85);
            for (int i = 0; i < 3000 && !access(arm, F_OK); ++i)
                usleep(10000);
            if (!access(arm, F_OK) || errno != ENOENT)
                _exit(86);
        }
    }
    errno = saved;
    return rc;
}
