// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Test-only glibc probe. Records malloc sizes equal to one frame payload.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

extern void *__libc_malloc(size_t size);

static int log_fd = -1;

static void open_log(void) __attribute__((constructor));
static void open_log(void)
{
    const char *path = getenv("TIDEFS_FRAME_ALLOC_LOG");
    if (!path || (log_fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600)) < 0)
        _exit(191);
}

void *malloc(size_t size)
{
    void *result = __libc_malloc(size);
    if (size == 4096 - 64 && log_fd >= 0) {
        struct timespec now;
        if (clock_gettime(CLOCK_REALTIME, &now))
            _exit(192);
        uint64_t stamp = (uint64_t)now.tv_sec * 1000000000 + now.tv_nsec;
        if (write(log_fd, &stamp, sizeof stamp) != sizeof stamp)
            _exit(193);
    }
    return result;
}
