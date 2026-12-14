// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <time.h>
#include <unistd.h>

// Delay only the test owner's next lookup of its exact new FUSE mount.
static atomic_int mounted;

int mount(const char *source, const char *target, const char *type,
          unsigned long flags, const void *data)
{
    int (*next)(const char *, const char *, const char *, unsigned long, const void *) =
        dlsym(RTLD_NEXT, "mount");
    const char *selected = getenv("TIDEFS_TEST_FUSE_MOUNT");
    int result = next(source, target, type, flags, data);
    if (result == 0 && selected != NULL && strcmp(target, selected) == 0 &&
        type != NULL && strcmp(type, "fuse") == 0)
        atomic_store(&mounted, 1);
    return result;
}

char *realpath(const char *path, char *resolved)
{
    char *(*next)(const char *, char *) = dlsym(RTLD_NEXT, "realpath");
    const char *selected = getenv("TIDEFS_TEST_FUSE_MOUNT");
    if (selected == NULL || strcmp(path, selected) != 0 || !atomic_exchange(&mounted, 0))
        return next(path, resolved);

    const char *marker = getenv("TIDEFS_TEST_CAPTURE_WAITING");
    const char *resume = getenv("TIDEFS_TEST_CAPTURE_RELEASE");
    if (marker != NULL && resume != NULL) {
        int fd = open(marker, O_CREAT | O_WRONLY | O_CLOEXEC, 0600);
        if (fd >= 0) {
            close(fd);
            const struct timespec tick = { .tv_nsec = 5000000 };
            for (int i = 0; i < 1600 && access(resume, F_OK) != 0; ++i)
                nanosleep(&tick, NULL);
        }
    }
    if (getenv("TIDEFS_TEST_RESUME_CAPTURE") != NULL)
        return next(path, resolved);
    errno = EIO;
    return NULL;
}
