// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

// The session records that its request loop stopped before logging this line
// and starting teardown. Delay only the marker for this test's exact child.
ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*next)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    ssize_t written = next(fd, buf, count);
    int saved = errno;
    const char *path = getenv("TIDEFS_TEST_STOPPED_CHILD");
    static _Thread_local char line[1024];
    static _Thread_local size_t used;
    const char *bytes = buf;
    if (fd != STDERR_FILENO || path == NULL) {
        errno = saved;
        return written;
    }

    for (ssize_t i = 0; i < written; ++i) {
        if (bytes[i] != '\n') {
            if (used < sizeof(line) - 1)
                line[used++] = bytes[i];
            continue;
        }
        line[used] = '\0';
        used = 0;
        const char *prefix = "FUSE session run loop exiting on mount ";
        size_t length = strlen(prefix);
        size_t path_len = strlen(path);
        if (strncmp(line, prefix, length) != 0 || path_len >= sizeof(line) - length - 1 ||
            strncmp(line + length, path, path_len) != 0 || line[length + path_len] != ':')
            continue;
        const char *marker = getenv("TIDEFS_TEST_TEARDOWN_WAITING");
        const char *resume = getenv("TIDEFS_TEST_TEARDOWN_RELEASE");
        if (marker == NULL || resume == NULL)
            continue;
        int ready = open(marker, O_CREAT | O_WRONLY | O_CLOEXEC, 0600);
        if (ready >= 0) {
            close(ready);
            const struct timespec tick = { .tv_nsec = 5000000 };
            for (int attempt = 0; attempt < 3000 && access(resume, F_OK) != 0; ++attempt)
                nanosleep(&tick, NULL);
            const char *finished = getenv("TIDEFS_TEST_TEARDOWN_RESUMED");
            if (finished != NULL) {
                int done = open(finished, O_CREAT | O_WRONLY | O_CLOEXEC, 0600);
                if (done >= 0)
                    close(done);
            }
        }
    }
    errno = saved;
    return written;
}
