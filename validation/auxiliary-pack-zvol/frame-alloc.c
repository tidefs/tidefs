// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Test-only glibc probe. Records allocations of one selected size.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>

extern void *__libc_malloc(size_t size);
#ifdef TIDEFS_COUNT_CALLOC
extern void *__libc_calloc(size_t count, size_t size);
#endif
#ifdef TIDEFS_COUNT_REALLOC
extern void *__libc_realloc(void *ptr, size_t size);
#endif

#ifndef TIDEFS_PROBE_BYTES
#define TIDEFS_PROBE_BYTES (4096 - 64)
#endif

static int log_fd = -1;

static void open_log(void) __attribute__((constructor));
static void open_log(void)
{
    const char *path = getenv("TIDEFS_FRAME_ALLOC_LOG");
    if (!path || (log_fd = open(path, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600)) < 0)
        _exit(191);
}

static void record_size(size_t size)
{
#ifdef TIDEFS_PROBE_MINIMUM
    int selected = size >= TIDEFS_PROBE_BYTES;
#else
    int selected = size == TIDEFS_PROBE_BYTES;
#endif
    if (selected && log_fd >= 0) {
        struct timespec now;
        if (clock_gettime(CLOCK_REALTIME, &now))
            _exit(192);
        uint64_t stamp = (uint64_t)now.tv_sec * 1000000000 + now.tv_nsec;
        if (write(log_fd, &stamp, sizeof stamp) != sizeof stamp)
            _exit(193);
    }
}

void *malloc(size_t size)
{
    void *result = __libc_malloc(size);
    if (result)
        record_size(size);
    return result;
}

#ifdef TIDEFS_COUNT_REALLOC
void *realloc(void *ptr, size_t size)
{
    void *result = __libc_realloc(ptr, size);
    if (result)
        record_size(size);
    return result;
}
#endif

#ifdef TIDEFS_COUNT_CALLOC
void *calloc(size_t count, size_t size)
{
    void *result = __libc_calloc(count, size);
    if (result && size && count <= SIZE_MAX / size)
        record_size(count * size);
    return result;
}
#endif
